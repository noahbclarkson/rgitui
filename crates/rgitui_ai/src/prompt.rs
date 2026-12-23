//! Prompt construction.
//!
//! Every task shares the same parts — the rules for writing a message, the
//! diff rendered through [`crate::diff_filter`], the optional project context
//! and style examples — and differs only in its opening instruction and in
//! what it is given to describe.

use std::path::Path;

use gpui::SharedString;
use rgitui_git::PromptFileDiff;
use rgitui_i18n::t;
use rgitui_settings::{AiMessageOptions, CommitBody, CommitEmoji, CommitScope};

use crate::diff_filter::{render_files, withheld_files};
use crate::tools::{resolve_readable, safe_truncate};

/// Commit message style options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitStyle {
    /// Conventional Commits format: `feat(scope): description`.
    ///
    /// The default, matching `default_commit_style()` in settings. The two
    /// used to disagree, so an unrecognised string quietly produced a
    /// different style than a fresh install.
    #[default]
    Conventional,
    /// Plain English descriptive format.
    Descriptive,
    /// One-line brief format.
    Brief,
}

impl CommitStyle {
    pub const ALL: &'static [CommitStyle] = &[
        CommitStyle::Conventional,
        CommitStyle::Descriptive,
        CommitStyle::Brief,
    ];

    /// The persisted id.
    pub fn id(self) -> &'static str {
        match self {
            CommitStyle::Conventional => "conventional",
            CommitStyle::Descriptive => "descriptive",
            CommitStyle::Brief => "brief",
        }
    }

    /// The name shown wherever a style is chosen.
    pub fn name(self) -> SharedString {
        match self {
            CommitStyle::Conventional => t!("ai.style.conventional"),
            CommitStyle::Descriptive => t!("ai.style.descriptive"),
            CommitStyle::Brief => t!("ai.style.brief"),
        }
    }

    /// A representative first line, so the three labels stop being guesses
    /// until the user has seen output.
    pub fn example(self) -> &'static str {
        match self {
            CommitStyle::Conventional => "feat(diff): add word-level intra-line highlighting",
            CommitStyle::Descriptive => "Add word-level highlighting inside changed diff lines",
            CommitStyle::Brief => "Highlight intra-line diff changes",
        }
    }

    /// Parse a persisted id. Unlike the old `FromStr` — whose `Infallible`
    /// error type made every caller's fallback branch unreachable — an
    /// unrecognised value is reported rather than silently becoming a style
    /// the user never chose.
    pub fn from_id(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|style| style.id() == normalized)
    }

    /// How the subject line is shaped.
    fn subject_instruction(self, scope: CommitScope) -> &'static str {
        match (self, scope) {
            (CommitStyle::Conventional, CommitScope::Auto) => {
                "Use the Conventional Commits format: <type>(<scope>): <description>\n\
                 Types: feat, fix, docs, style, refactor, perf, test, build, ci, chore\n\
                 Name a scope only when one area of the code is clearly the subject."
            }
            (CommitStyle::Conventional, CommitScope::Never) => {
                "Use the Conventional Commits format without a scope: <type>: <description>\n\
                 Types: feat, fix, docs, style, refactor, perf, test, build, ci, chore"
            }
            (CommitStyle::Descriptive, _) => {
                "Write a clear, descriptive subject line in imperative mood."
            }
            (CommitStyle::Brief, _) => "Write a concise subject line in imperative mood.",
        }
    }

    /// The brief style is one line by definition, whatever the body option.
    fn body(self, body: CommitBody) -> CommitBody {
        match self {
            CommitStyle::Brief => CommitBody::None,
            _ => body,
        }
    }
}

impl std::str::FromStr for CommitStyle {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_id(s).ok_or(())
    }
}

/// Cap on the diff included in the prompt.
///
/// In the tool loop the whole prompt is re-sent every iteration, so a larger
/// cap costs its size again on every round trip.
pub(crate) const MAX_DIFF_BYTES: usize = 40_000;

/// Cap on the changed-file list included in the prompt.
///
/// A `git add .` that swept in a vendored tree stages thousands of files, and
/// one line each put the whole prompt past a model's context window before the
/// diff was even reached.
pub(crate) const MAX_SUMMARY_BYTES: usize = 8_000;

/// Truncate the changed-file list at a line boundary, saying how many files
/// are listed out of how many changed rather than stopping silently.
pub(crate) fn truncate_summary(summary: &str, max_bytes: usize) -> String {
    if summary.len() <= max_bytes {
        return summary.to_string();
    }
    let total = summary.lines().count();
    let truncated = safe_truncate(summary, max_bytes);
    let cut = truncated.rfind('\n').unwrap_or(truncated.len());
    let kept = &truncated[..cut];
    format!(
        "{}\n\n[showing {} of {} changed files]",
        kept,
        kept.lines().count(),
        total
    )
}

/// One line per file: status, path and size, with a note on any file whose
/// content the diff below leaves out.
pub(crate) fn file_summary(files: &[PromptFileDiff]) -> String {
    let lines: Vec<String> = files
        .iter()
        .zip(withheld_files(files))
        .map(|(file, withheld)| {
            let note = match withheld {
                Some(_) => " (content not shown)",
                None if file.binary => " (binary)",
                None => "",
            };
            format!(
                "{} {} (+{} -{}){}",
                file.status, file.path, file.additions, file.deletions, note
            )
        })
        .collect();
    truncate_summary(&lines.join("\n"), MAX_SUMMARY_BYTES)
}

const TOOL_PARAGRAPH: &str = "You have access to tools to get more context about the repository. Use them if you need to:\n\
     - Understand what a changed file does (get_file_content)\n\
     - See the commit message style used in this project (get_recent_commits)\n\
     - Understand how a file has evolved (get_file_history)\n\n\
     Only use tools if the diff is unclear and you need more context. If the changes are self-explanatory, generate the commit message directly.\n\n";

/// Everything a prompt draws on besides the change itself.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PromptContext<'a> {
    pub project_context: Option<&'a str>,
    /// Recent commit subjects to match, newest first.
    pub examples: &'a [String],
    pub with_tools: bool,
}

/// The rules for writing one commit message under `options`. Pure, and the
/// same text whether one message or three are asked for.
pub(crate) fn commit_rules(
    style: CommitStyle,
    options: &AiMessageOptions,
    has_examples: bool,
) -> String {
    let mut rules = vec![
        style.subject_instruction(options.scope).to_string(),
        format!(
            "Keep the subject line under {} characters.",
            options.subject_limit
        ),
    ];
    if options.emoji == CommitEmoji::Gitmoji {
        rules.push(
            "Start the subject line with one gitmoji that fits the change, for example \
             ✨ for a feature, 🐛 for a fix, ♻️ for a refactor or 📝 for documentation."
                .to_string(),
        );
    }
    rules.push(
        match style.body(options.body) {
            CommitBody::None => "Write the subject line only, with no body.",
            CommitBody::Short => {
                "Add a blank line, then one or two sentences on what changed and why."
            }
            CommitBody::Detailed => {
                "Add a blank line then a detailed body that explains what changed and why.\n\
                 List the key changes as bullet points if there are multiple distinct changes.\n\
                 Wrap body lines at 72 characters."
            }
        }
        .to_string(),
    );
    match options.language.trim() {
        "" if has_examples => rules.push(
            "Write in the same language as the recent commit subjects listed below.".to_string(),
        ),
        "" => {}
        language => rules.push(format!("Write the message in {language}.")),
    }
    rules.join("\n")
}

/// The custom instructions block, which always comes last so it can refine
/// anything before it.
fn custom_section(options: &AiMessageOptions) -> String {
    match options.custom_instructions.trim() {
        "" => String::new(),
        text => format!("\n\nAdditional instructions from the user:\n{text}"),
    }
}

fn examples_section(examples: &[String]) -> String {
    if examples.is_empty() {
        return String::new();
    }
    let list: Vec<String> = examples
        .iter()
        .map(|subject| format!("- {subject}"))
        .collect();
    format!(
        "Recent commit subjects in this repository, newest first. Match their style, \
         tone and conventions:\n{}\n\n",
        list.join("\n")
    )
}

fn context_section(project_context: Option<&str>) -> String {
    match project_context {
        Some(context) => format!("Project Context:\n{context}\n\n"),
        None => String::new(),
    }
}

/// What a commit prompt describes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CommitPrompt<'a> {
    pub files: &'a [PromptFileDiff],
    pub style: CommitStyle,
    /// The message of the commit being amended, to be improved rather than
    /// replaced from scratch.
    pub existing_message: Option<&'a str>,
    /// Ask for three alternatives instead of one message.
    pub alternatives: bool,
}

/// The line that separates alternatives in a reply asking for three.
pub(crate) const ALTERNATIVE_SEPARATOR: &str = "---";

/// Build a commit-message prompt.
pub(crate) fn build_commit_prompt(
    prompt: CommitPrompt<'_>,
    options: &AiMessageOptions,
    context: PromptContext<'_>,
) -> String {
    let intro = if prompt.alternatives {
        format!(
            "You are a Git commit message generator. Write exactly three different commit \
             messages for the same change, each complete and each following the rules below. \
             Separate them with a line containing only {ALTERNATIVE_SEPARATOR}. No other text, \
             no numbering, no code blocks."
        )
    } else {
        "You are a Git commit message generator. Generate ONLY the commit message, nothing else.\n\
         No markdown formatting, no code blocks, no explanations."
            .to_string()
    };
    let rules = commit_rules(prompt.style, options, !context.examples.is_empty());
    let tool_section = if context.with_tools {
        TOOL_PARAGRAPH
    } else {
        ""
    };
    let existing = match prompt.existing_message.map(str::trim) {
        Some(message) if !message.is_empty() => format!(
            "This change amends an existing commit whose message is below. Improve that \
             message so it describes the whole change, keeping whatever is still accurate:\n\
             {message}\n\n"
        ),
        _ => String::new(),
    };

    format!(
        "{intro}\n\n\
         {rules}\n\n\
         {tool_section}\
         {context}\
         {examples}\
         {existing}\
         Files changed:\n{summary}\n\n\
         Diff:\n{diff}{custom}",
        context = context_section(context.project_context),
        examples = examples_section(context.examples),
        summary = file_summary(prompt.files),
        diff = render_files(prompt.files, MAX_DIFF_BYTES),
        custom = custom_section(options),
    )
}

/// Build a pull-request prompt from the branch's commits and its diff.
pub(crate) fn build_pull_request_prompt(
    base: &str,
    head: &str,
    commit_messages: &[String],
    files: &[PromptFileDiff],
    options: &AiMessageOptions,
    context: PromptContext<'_>,
) -> String {
    let language = match options.language.trim() {
        "" => "Write in the same language as the commit messages.".to_string(),
        language => format!("Write in {language}."),
    };
    let commits = commit_messages
        .iter()
        .map(|message| format!("- {}", message.replace('\n', "\n  ")))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "You write GitHub pull request titles and descriptions. Reply with the title on the \
         first line, then a blank line, then the description in GitHub Markdown: a short \
         paragraph on what the pull request does and why, then a bulleted list of the notable \
         changes. Keep the title under 72 characters. No other text, and no code fence around \
         the reply.\n{language}\n\n\
         {context}\
         The pull request merges {head} into {base}.\n\n\
         Commits, oldest first:\n{commits}\n\n\
         Files changed:\n{summary}\n\n\
         Diff:\n{diff}{custom}",
        context = context_section(context.project_context),
        summary = file_summary(files),
        diff = render_files(files, MAX_DIFF_BYTES),
        custom = custom_section(options),
    )
}

/// A sample message showing what `options` produce in `style`, for the live
/// example in Settings. Pure.
pub fn example_message(style: CommitStyle, options: &AiMessageOptions) -> String {
    let mut subject = match (style, options.scope) {
        (CommitStyle::Conventional, CommitScope::Never) => {
            "feat: add word-level intra-line highlighting".to_string()
        }
        _ => style.example().to_string(),
    };
    if options.emoji == CommitEmoji::Gitmoji {
        subject = format!("✨ {subject}");
    }
    match style.body(options.body) {
        CommitBody::None => subject,
        CommitBody::Short => format!(
            "{subject}\n\nShow which words changed inside each modified line, so small edits \
             stand out."
        ),
        CommitBody::Detailed => format!(
            "{subject}\n\nShow which words changed inside each modified line.\n\n\
             - Compute word diffs for every changed line pair\n\
             - Draw them over the syntax highlighting"
        ),
    }
}

pub(crate) const PROJECT_CONTEXT_FILES: &[&str] = &["README.md", "CLAUDE.md", "AGENTS.md"];

/// About 4k tokens at roughly four bytes a token, which is what Settings says
/// the project context costs. It is sent again on every tool round.
pub(crate) const MAX_PROJECT_CONTEXT_BYTES: usize = 16_000;

// The Settings text promises about 4k tokens; raising the cap past that makes
// it untrue, so the build refuses.
const _: () = assert!(MAX_PROJECT_CONTEXT_BYTES / 4 <= 4_096);

/// Appended to a context file that did not fit in the remaining budget, so
/// the model is told the file is partial rather than reading a sentence that
/// stops mid-word.
const TRUNCATION_MARKER: &str = "\n[project context truncated]";

/// Read the project-context files, if any exist. Blocking I/O — call it from a
/// background task.
///
/// Context injection is on by default, so this runs against whatever a freshly
/// cloned repository contains: every read is confined to the checkout and
/// bounded by the remaining budget before any bytes are taken.
pub(crate) fn collect_project_context(repo_path: &Path) -> Option<String> {
    let canonical_repo = repo_path.canonicalize().ok()?;
    let mut combined = String::new();

    for filename in PROJECT_CONTEXT_FILES {
        let header = format!("=== {filename} ===\n");
        // The header, the marker and the separator come out of the same
        // budget, so a file that fills it cannot push the total over.
        let overhead = header.len() + TRUNCATION_MARKER.len() + 2;
        let Some(remaining) = MAX_PROJECT_CONTEXT_BYTES
            .checked_sub(combined.len() + overhead)
            .filter(|remaining| *remaining > 0)
        else {
            break;
        };
        let Some((contents, truncated)) = read_context_file(&canonical_repo, filename, remaining)
        else {
            continue;
        };
        if contents.trim().is_empty() {
            continue;
        }
        combined.push_str(&header);
        combined.push_str(&contents);
        if truncated {
            combined.push_str(TRUNCATION_MARKER);
        }
        combined.push_str("\n\n");
    }

    (!combined.is_empty()).then_some(combined)
}

/// Read at most `limit` bytes of one project-context file. Reports whether the
/// file was cut short.
///
/// [`resolve_readable`] is what stops a cloned repository shipping `README.md`
/// as a symlink to `.env` or `.git/config` and having the first generated
/// commit message upload it. A context file that git ignores is still read
/// when it is an ordinary file: it is the user's own. The limit is applied while reading rather than
/// after, so a huge file cannot be pulled into memory in full only to be
/// truncated.
fn read_context_file(
    canonical_repo: &Path,
    filename: &str,
    limit: usize,
) -> Option<(String, bool)> {
    use std::io::Read as _;

    let canonical_file = resolve_readable(canonical_repo, filename).ok()?;
    if !canonical_file.is_file() {
        return None;
    }

    let file = std::fs::File::open(&canonical_file).ok()?;
    // A few bytes past the limit, so a character straddling the boundary still
    // has all of its bytes present and the overshoot reveals a longer file.
    let mut bytes = Vec::new();
    file.take(limit as u64 + 4).read_to_end(&mut bytes).ok()?;
    let truncated = bytes.len() > limit;

    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        // `error_len() == None` means the input ended mid-character, which is
        // this function's own doing. Genuinely invalid bytes are rejected, as
        // they are everywhere else the model is shown a file.
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    Some((safe_truncate(text, limit).to_string(), truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn file(path: &str, patch: &str) -> PromptFileDiff {
        PromptFileDiff {
            path: path.to_string(),
            status: 'M',
            patch: patch.to_string(),
            additions: 1,
            deletions: 0,
            generated: false,
            binary: false,
        }
    }

    fn no_context() -> PromptContext<'static> {
        PromptContext {
            project_context: None,
            examples: &[],
            with_tools: false,
        }
    }

    fn commit(files: &[PromptFileDiff], style: CommitStyle) -> CommitPrompt<'_> {
        CommitPrompt {
            files,
            style,
            existing_message: None,
            alternatives: false,
        }
    }

    // ── CommitStyle ───────────────────────────────────────────────

    #[test]
    fn commit_style_round_trips_through_its_id() {
        for style in CommitStyle::ALL {
            assert_eq!(CommitStyle::from_id(style.id()), Some(*style));
        }
    }

    /// The settings default was `"conventional"` while the enum default was
    /// `Descriptive`, so a typo silently produced a style the user never
    /// chose. The two now agree, and an unknown value is reported.
    #[test]
    fn the_enum_default_matches_the_settings_default() {
        assert_eq!(CommitStyle::default().id(), "conventional");
    }

    #[test]
    fn an_unknown_style_is_reported_rather_than_silently_substituted() {
        assert_eq!(
            CommitStyle::from_id("Conventional"),
            Some(CommitStyle::Conventional)
        );
        assert_eq!(CommitStyle::from_id("verbose"), None);
        assert_eq!("verbose".parse::<CommitStyle>(), Err(()));
    }

    /// The pills used to show `conventional`; the names are what a person
    /// reads.
    #[test]
    fn every_style_has_a_name_that_is_not_its_id() {
        for style in CommitStyle::ALL {
            assert!(!style.name().is_empty());
            assert_ne!(style.name().as_ref(), style.id());
            assert!(!style.example().is_empty());
        }
    }

    // ── rules from the options ────────────────────────────────────

    #[test]
    fn every_style_gets_distinct_rules() {
        let options = AiMessageOptions::default();
        let mut rules: Vec<String> = CommitStyle::ALL
            .iter()
            .map(|style| commit_rules(*style, &options, false))
            .collect();
        rules.sort_unstable();
        rules.dedup();
        assert_eq!(rules.len(), CommitStyle::ALL.len());
    }

    #[test]
    fn the_subject_limit_and_scope_options_reach_the_rules() {
        let options = AiMessageOptions {
            subject_limit: 50,
            scope: CommitScope::Never,
            ..AiMessageOptions::default()
        };
        let rules = commit_rules(CommitStyle::Conventional, &options, false);
        assert!(rules.contains("under 50 characters"));
        assert!(rules.contains("without a scope"));
    }

    #[test]
    fn gitmoji_and_body_length_change_the_rules() {
        let options = AiMessageOptions {
            emoji: CommitEmoji::Gitmoji,
            body: CommitBody::Short,
            ..AiMessageOptions::default()
        };
        let rules = commit_rules(CommitStyle::Descriptive, &options, false);
        assert!(rules.contains("gitmoji"));
        assert!(rules.contains("one or two sentences"));
        // Brief is one line whatever the body option says.
        assert!(commit_rules(CommitStyle::Brief, &options, false).contains("no body"));
    }

    #[test]
    fn a_chosen_language_is_named_and_auto_follows_the_examples() {
        let german = AiMessageOptions {
            language: "German".into(),
            ..AiMessageOptions::default()
        };
        assert!(commit_rules(CommitStyle::Brief, &german, true).contains("in German"));
        let auto = AiMessageOptions::default();
        assert!(commit_rules(CommitStyle::Brief, &auto, true).contains("same language"));
        assert!(!commit_rules(CommitStyle::Brief, &auto, false).contains("language"));
    }

    // ── prompts ───────────────────────────────────────────────────

    #[test]
    fn the_tool_prompt_differs_from_the_plain_one_only_by_the_tool_paragraph() {
        let files = [file("a.rs", "+x\n")];
        let options = AiMessageOptions::default();
        let plain = build_commit_prompt(
            commit(&files, CommitStyle::Conventional),
            &options,
            no_context(),
        );
        let with_tools = build_commit_prompt(
            commit(&files, CommitStyle::Conventional),
            &options,
            PromptContext {
                with_tools: true,
                ..no_context()
            },
        );
        assert_eq!(with_tools.replace(TOOL_PARAGRAPH, ""), plain);
    }

    #[test]
    fn custom_instructions_come_last() {
        let files = [file("a.rs", "+x\n")];
        let options = AiMessageOptions {
            custom_instructions: "Mention the ticket number.".into(),
            ..AiMessageOptions::default()
        };
        let prompt =
            build_commit_prompt(commit(&files, CommitStyle::Brief), &options, no_context());
        assert!(prompt.trim_end().ends_with("Mention the ticket number."));
    }

    #[test]
    fn style_examples_are_listed_as_the_style_to_match() {
        let files = [file("a.rs", "+x\n")];
        let examples = vec!["fix(graph): keep lanes straight".to_string()];
        let prompt = build_commit_prompt(
            commit(&files, CommitStyle::Conventional),
            &AiMessageOptions::default(),
            PromptContext {
                examples: &examples,
                ..no_context()
            },
        );
        assert!(prompt.contains("Match their style"));
        assert!(prompt.contains("- fix(graph): keep lanes straight"));
    }

    #[test]
    fn an_amend_hands_the_model_the_message_to_improve() {
        let files = [file("a.rs", "+x\n")];
        let prompt = build_commit_prompt(
            CommitPrompt {
                existing_message: Some("feat: first draft"),
                ..commit(&files, CommitStyle::Brief)
            },
            &AiMessageOptions::default(),
            no_context(),
        );
        assert!(prompt.contains("amends an existing commit"));
        assert!(prompt.contains("feat: first draft"));
    }

    #[test]
    fn asking_for_alternatives_names_the_separator() {
        let files = [file("a.rs", "+x\n")];
        let prompt = build_commit_prompt(
            CommitPrompt {
                alternatives: true,
                ..commit(&files, CommitStyle::Brief)
            },
            &AiMessageOptions::default(),
            no_context(),
        );
        assert!(prompt.contains("three different commit messages"));
        assert!(prompt.contains(ALTERNATIVE_SEPARATOR));
    }

    #[test]
    fn a_staged_secret_is_listed_but_its_content_is_not_sent() {
        let files = [file(".env", "+TOKEN=hunter2\n"), file("a.rs", "+x\n")];
        let prompt = build_commit_prompt(
            commit(&files, CommitStyle::Brief),
            &AiMessageOptions::default(),
            no_context(),
        );
        assert!(!prompt.contains("hunter2"));
        assert!(prompt.contains("M .env (+1 -0) (content not shown)"));
    }

    #[test]
    fn project_context_is_included_only_when_present() {
        let files = [file("a.rs", "+x\n")];
        let options = AiMessageOptions::default();
        let without =
            build_commit_prompt(commit(&files, CommitStyle::Brief), &options, no_context());
        assert!(!without.contains("Project Context:"));
        let with = build_commit_prompt(
            commit(&files, CommitStyle::Brief),
            &options,
            PromptContext {
                project_context: Some("CTX"),
                ..no_context()
            },
        );
        assert!(with.contains("Project Context:\nCTX"));
    }

    #[test]
    fn a_pull_request_prompt_carries_the_branches_commits_and_diff() {
        let files = [file("a.rs", "+x\n")];
        let prompt = build_pull_request_prompt(
            "main",
            "feature",
            &["feat: add x\n\nbecause".to_string()],
            &files,
            &AiMessageOptions::default(),
            no_context(),
        );
        assert!(prompt.contains("merges feature into main"));
        assert!(prompt.contains("- feat: add x\n  \n  because"));
        assert!(prompt.contains("+x"));
    }

    #[test]
    fn the_example_reflects_the_options() {
        let plain = example_message(CommitStyle::Conventional, &AiMessageOptions::default());
        assert!(plain.starts_with("feat(diff):"));
        assert!(plain.contains("\n\n- "), "detailed body by default");

        let options = AiMessageOptions {
            emoji: CommitEmoji::Gitmoji,
            scope: CommitScope::Never,
            body: CommitBody::None,
            ..AiMessageOptions::default()
        };
        assert_eq!(
            example_message(CommitStyle::Conventional, &options),
            "✨ feat: add word-level intra-line highlighting"
        );
        assert!(!example_message(CommitStyle::Brief, &AiMessageOptions::default()).contains('\n'));
    }

    // ── the changed-file list ─────────────────────────────────────

    #[test]
    fn a_huge_changed_file_list_is_capped_and_says_how_many_it_shows() {
        let summary = (0..4_000)
            .map(|index| format!("M crates/rgitui_workspace/src/generated/file_{index:04}.rs"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(summary.len() > MAX_SUMMARY_BYTES);

        let out = truncate_summary(&summary, MAX_SUMMARY_BYTES);
        assert!(out.len() < summary.len());
        assert!(out.contains("of 4000 changed files]"), "{out}");
    }

    #[test]
    fn a_short_changed_file_list_is_passed_through_untouched() {
        let summary = "M src/main.rs\nA src/lib.rs";
        assert_eq!(truncate_summary(summary, MAX_SUMMARY_BYTES), summary);
    }

    // ── project context collection ────────────────────────────────

    #[test]
    fn no_context_files_yields_none() {
        let dir = TempDir::new().unwrap();
        assert!(collect_project_context(dir.path()).is_none());
    }

    #[test]
    fn one_context_file_is_wrapped_with_its_filename() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("README.md"), "hello").unwrap();
        let context = collect_project_context(dir.path()).unwrap();
        assert!(context.contains("=== README.md ==="));
        assert!(context.contains("hello"));
    }

    #[test]
    fn an_empty_context_file_is_skipped() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("README.md"), "   \n ").unwrap();
        assert!(collect_project_context(dir.path()).is_none());
    }

    #[test]
    fn every_context_file_is_collected_in_order() {
        let dir = TempDir::new().unwrap();
        for name in PROJECT_CONTEXT_FILES {
            std::fs::write(dir.path().join(name), format!("body of {name}")).unwrap();
        }
        let context = collect_project_context(dir.path()).unwrap();
        let readme = context.find("README.md").unwrap();
        let claude = context.find("CLAUDE.md").unwrap();
        assert!(readme < claude);
    }

    #[test]
    fn an_oversize_context_is_truncated_with_a_marker() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "x".repeat(MAX_PROJECT_CONTEXT_BYTES + 1_000),
        )
        .unwrap();
        let context = collect_project_context(dir.path()).unwrap();
        assert!(context.contains(TRUNCATION_MARKER));
        assert!(context.len() <= MAX_PROJECT_CONTEXT_BYTES);
    }

    /// Context injection is on by default, so a cloned repository could ship
    /// `README.md` as a symlink to a credential file and have the first
    /// generated commit message upload it.
    #[cfg(unix)]
    #[test]
    fn a_context_file_symlinked_outside_the_repo_is_not_read() {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("credentials");
        std::fs::write(&secret, "AWS_SECRET_ACCESS_KEY=hunter2").unwrap();

        let dir = TempDir::new().unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("README.md")).unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "in-repo guidance").unwrap();

        let context = collect_project_context(dir.path()).unwrap();
        assert!(!context.contains("hunter2"));
        assert!(!context.contains("README.md"));
        assert!(context.contains("in-repo guidance"));
    }

    /// The same trick inside the repository: the link's own name is innocent,
    /// and `.git/config` can hold a token in a remote URL.
    #[cfg(unix)]
    #[test]
    fn a_context_file_linked_to_a_secret_in_the_repo_is_not_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        assert!(rgitui_git::git_command()
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap()
            .success());
        std::fs::write(path.join(".gitignore"), "local.txt\nAGENTS.md\n").unwrap();
        std::fs::write(path.join("local.txt"), "hunter2").unwrap();
        std::fs::write(path.join(".env"), "TOKEN=hunter2").unwrap();
        std::fs::write(path.join(".git/token"), "hunter2").unwrap();
        std::fs::write(path.join("GUIDE.md"), "shared guidance").unwrap();
        // Ignored, but an ordinary file: the user's own notes.
        std::fs::write(path.join("AGENTS.md"), "private guidance").unwrap();

        for target in [".env", ".git/token", "local.txt"] {
            let link = path.join("README.md");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let context = collect_project_context(path).unwrap();
            assert!(!context.contains("hunter2"), "{target}: {context}");
            assert!(!context.contains("README.md"), "{target}: {context}");
            assert!(context.contains("private guidance"), "{target}: {context}");
        }

        // A link to an ordinary file is a common way to share one guide.
        std::os::unix::fs::symlink("GUIDE.md", path.join("CLAUDE.md")).unwrap();
        let context = collect_project_context(path).unwrap();
        assert!(context.contains("shared guidance"), "{context}");
    }

    /// The budget used to be applied after every file had been read in full,
    /// so one huge file allocated its whole size before being thrown away.
    #[test]
    fn no_single_context_file_is_read_beyond_the_budget() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "x".repeat(MAX_PROJECT_CONTEXT_BYTES * 4),
        )
        .unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "y".repeat(1_000)).unwrap();

        let context = collect_project_context(dir.path()).unwrap();
        assert!(context.len() <= MAX_PROJECT_CONTEXT_BYTES);
        // The second file is skipped rather than read: the budget was already
        // spent by the first.
        assert!(!context.contains("CLAUDE.md"));
    }

    /// A multi-byte character straddling the read boundary must not make the
    /// whole file vanish.
    #[test]
    fn a_character_split_by_the_budget_does_not_discard_the_file() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "é".repeat(MAX_PROJECT_CONTEXT_BYTES),
        )
        .unwrap();
        let context = collect_project_context(dir.path()).unwrap();
        assert!(context.contains("README.md"));
        assert!(context.contains('é'));
    }
}
