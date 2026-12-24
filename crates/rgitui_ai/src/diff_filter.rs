//! What of a diff may be shown to a provider, and how much of it.
//!
//! One rule set serves both the prompt and the `get_diff` tool, so a file the
//! prompt withholds cannot be fetched by asking for it:
//!
//! - **Withheld**: anything [`denied_path`] refuses — credentials, keys, git
//!   internals. Only its name and size go out. So is a file that gains lines
//!   the same diff takes out of one of those: a renamed or moved secret.
//! - **Summarised**: lockfiles and generated files. They are real changes, but
//!   their content says nothing a commit message needs and can be large enough
//!   to crowd out every source file.
//!
//! The byte budget is shared fairly: the smallest files go in whole and the
//! largest split what is left, instead of cutting the concatenated patch from
//! the top, which let one early lockfile fill the whole budget.

use std::collections::HashSet;

use rgitui_git::PromptFileDiff;

use crate::tools::{denied_path, safe_truncate};

/// Why a file's content was not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld {
    /// Credentials, keys or git internals.
    Secret,
    /// A dependency lockfile.
    Lockfile,
    /// Generated or minified output.
    Generated,
}

/// Lockfiles by exact name. `*.lock` covers Cargo, yarn, Gemfile, poetry,
/// composer and most others.
const LOCKFILE_NAMES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "go.sum",
];

/// Directories whose contents are build output.
const GENERATED_DIRECTORIES: &[&str] = &["dist"];

/// Whether `path`'s content must stay out of the prompt, and why. `generated`
/// is the `linguist-generated` attribute from `.gitattributes`.
pub fn withhold_reason(path: &str, generated: bool) -> Option<Withheld> {
    if denied_path(path).is_some() {
        return Some(Withheld::Secret);
    }
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let components: Vec<&str> = normalized.split('/').filter(|c| !c.is_empty()).collect();
    let file_name = components.last().copied().unwrap_or_default();

    if file_name.ends_with(".lock") || LOCKFILE_NAMES.contains(&file_name) {
        return Some(Withheld::Lockfile);
    }
    if generated
        || file_name.contains(".min.")
        || components[..components.len().saturating_sub(1)]
            .iter()
            .any(|dir| GENERATED_DIRECTORIES.contains(dir))
    {
        return Some(Withheld::Generated);
    }
    None
}

/// Which of `files` must stay out, in the same order, judged together.
///
/// A name alone says nothing about `.env` renamed to `settings.txt`, which
/// arrives as one file deleted and another added. Rename detection would miss
/// one edited heavily or in a very large change, so what counts is the content:
/// a file that adds a line removed from a secret file is withheld as well.
pub fn withheld_files(files: &[PromptFileDiff]) -> Vec<Option<Withheld>> {
    let by_name: Vec<Option<Withheld>> = files
        .iter()
        .map(|file| withhold_reason(&file.path, file.generated))
        .collect();
    let removed: HashSet<&str> = files
        .iter()
        .zip(&by_name)
        .filter(|(_, reason)| **reason == Some(Withheld::Secret))
        .flat_map(|(file, _)| telling_lines(&file.patch, '-'))
        .collect();
    if removed.is_empty() {
        return by_name;
    }
    files
        .iter()
        .zip(by_name)
        .map(|(file, reason)| {
            reason.or_else(|| {
                telling_lines(&file.patch, '+')
                    .any(|line| removed.contains(line))
                    .then_some(Withheld::Secret)
            })
        })
        .collect()
}

/// The lines of `patch` marked with `mark`, without marks and indentation.
/// Lines too short to tell anything, such as a closing brace, are left out. A
/// combined diff marks a line once per parent, so any mark counts.
fn telling_lines(patch: &str, mark: char) -> impl Iterator<Item = &str> {
    const MARKS: [char; 3] = ['+', '-', ' '];
    patch
        .lines()
        .skip_while(|line| !line.starts_with("@@"))
        .filter(|line| !line.starts_with("@@"))
        .filter_map(move |line| {
            let body = line.trim_start_matches(MARKS);
            let marks = &line[..line.len() - body.len()];
            let body = body.trim();
            let telling = body.chars().filter(|c| c.is_alphanumeric()).count() >= 4;
            (telling && marks.contains(mark)).then_some(body)
        })
}

/// The one line that stands in for a withheld file.
pub fn placeholder(path: &str, changed_lines: usize, reason: Withheld) -> String {
    let what = match reason {
        Withheld::Secret => "content withheld",
        Withheld::Lockfile => "lockfile, content omitted",
        Withheld::Generated => "generated file, content omitted",
    };
    format!("[{path}: {changed_lines} lines changed, {what}]\n")
}

/// Reserved per truncated file for the note that says so.
const TRUNCATION_NOTE_RESERVE: usize = 96;

/// Render `files` as one diff of at most about `budget` bytes, in their
/// original order.
///
/// Every file appears: withheld ones as a placeholder line, the rest as much
/// of their patch as their share allows. Shares are handed out smallest file
/// first, each taking what it needs up to an equal split of what remains, so
/// the remainder ends up with the largest files.
pub fn render_files(files: &[PromptFileDiff], budget: usize) -> String {
    let texts: Vec<String> = files
        .iter()
        .zip(withheld_files(files))
        .map(|(file, withheld)| match withheld {
            Some(reason) => placeholder(&file.path, file.changed_lines(), reason),
            None => ensure_trailing_newline(&file.patch),
        })
        .collect();

    let shares = fair_shares(&texts.iter().map(String::len).collect::<Vec<_>>(), budget);
    let mut out = String::new();
    for ((file, text), share) in files.iter().zip(&texts).zip(shares) {
        if text.len() <= share {
            out.push_str(text);
            continue;
        }
        let keep = share.saturating_sub(TRUNCATION_NOTE_RESERVE);
        let truncated = safe_truncate(text, keep);
        let cut = truncated.rfind('\n').map_or(0, |index| index + 1);
        out.push_str(&truncated[..cut]);
        out.push_str(&format!(
            "[{}: diff truncated, showing {} of {} bytes]\n",
            file.path,
            cut,
            text.len()
        ));
    }
    out
}

/// Each length's share of `budget`. Pure, so the split is testable on its own.
///
/// Lengths are visited shortest first; each gets what it asks for, capped at
/// an equal split of what is still unallocated among those not yet visited.
pub fn fair_shares(lengths: &[usize], budget: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|&index| lengths[index]);
    let mut shares = vec![0; lengths.len()];
    let mut remaining = budget;
    for (visited, &index) in order.iter().enumerate() {
        let left = lengths.len() - visited;
        let share = lengths[index].min(remaining / left);
        shares[index] = share;
        remaining -= share;
    }
    shares
}

/// Split unified-diff output, as `git diff` or `git show` print it, into the
/// text before the first file and one entry per file.
///
/// A conflicted file or a merge is printed as a combined diff, headed
/// `diff --cc` or `diff --combined`. Those start a file too: left in the
/// preamble or in the file before, their content would skip the rules here.
///
/// Counts come from the `+`/`-` lines of each section; status and the
/// generated flag are left for the caller.
pub fn split_unified_diff(text: &str) -> (String, Vec<PromptFileDiff>) {
    let mut preamble = String::new();
    let mut files: Vec<PromptFileDiff> = Vec::new();
    // A combined diff has one `+`/`-` column per parent, as many as its hunk
    // header has `@` beyond the first. Zero until that header.
    let mut combined_columns: Option<usize> = None;
    for line in text.split_inclusive('\n') {
        let combined_header = line
            .strip_prefix("diff --cc ")
            .or_else(|| line.strip_prefix("diff --combined "));
        let path = match combined_header {
            Some(header) => Some(header.trim_end().trim_matches('"').to_string()),
            None => line
                .strip_prefix("diff --git ")
                .map(|header| path_from_header(header.trim_end())),
        };
        if let Some(path) = path {
            combined_columns = combined_header.map(|_| 0);
            files.push(PromptFileDiff {
                path,
                status: 'M',
                patch: String::new(),
                additions: 0,
                deletions: 0,
                generated: false,
                binary: false,
            });
        }
        let Some(file) = files.last_mut() else {
            preamble.push_str(line);
            continue;
        };
        if let Some(columns) = combined_columns.as_mut() {
            if line.starts_with("@@@") {
                *columns = line.bytes().take_while(|byte| *byte == b'@').count() - 1;
            } else {
                let marks = &line.as_bytes()[..line.len().min(*columns)];
                if marks.contains(&b'+') {
                    file.additions += 1;
                } else if marks.contains(&b'-') {
                    file.deletions += 1;
                }
            }
            file.binary |= line.starts_with("Binary files ");
        } else if line.starts_with('+') && !line.starts_with("+++ ") {
            file.additions += 1;
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            file.deletions += 1;
        } else if line.starts_with("Binary files ") {
            file.binary = true;
        }
        file.patch.push_str(line);
    }
    (preamble, files)
}

/// The new-side path of a `diff --git a/<old> b/<new>` header.
fn path_from_header(header: &str) -> String {
    let unquoted = header.replace('"', "");
    match unquoted.rfind(" b/") {
        Some(index) => unquoted[index + 3..].to_string(),
        None => unquoted.strip_prefix("a/").unwrap_or(&unquoted).to_string(),
    }
}

fn ensure_trailing_newline(text: &str) -> String {
    if text.is_empty() || text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, patch: &str) -> PromptFileDiff {
        PromptFileDiff {
            path: path.to_string(),
            status: 'M',
            patch: patch.to_string(),
            additions: patch.lines().filter(|l| l.starts_with('+')).count(),
            deletions: patch.lines().filter(|l| l.starts_with('-')).count(),
            generated: false,
            binary: false,
        }
    }

    // ── the rule set ──────────────────────────────────────────────

    #[test]
    fn credentials_are_withheld_wherever_they_sit() {
        for path in [".env", "app/.env.local", "certs/server.pem", ".git/config"] {
            assert_eq!(
                withhold_reason(path, false),
                Some(Withheld::Secret),
                "{path}"
            );
        }
    }

    #[test]
    fn lockfiles_are_summarised() {
        for path in [
            "Cargo.lock",
            "web/yarn.lock",
            "package-lock.json",
            "pnpm-lock.yaml",
            "go.sum",
        ] {
            assert_eq!(
                withhold_reason(path, false),
                Some(Withheld::Lockfile),
                "{path}"
            );
        }
    }

    #[test]
    fn generated_output_is_summarised() {
        assert_eq!(
            withhold_reason("static/app.min.js", false),
            Some(Withheld::Generated)
        );
        assert_eq!(
            withhold_reason("web/dist/bundle.js", false),
            Some(Withheld::Generated)
        );
        assert_eq!(
            withhold_reason("src/schema.rs", true),
            Some(Withheld::Generated)
        );
    }

    #[test]
    fn ordinary_source_is_shown() {
        for path in [
            "src/main.rs",
            "src/lock.rs",
            "docs/distribution.md",
            "src/dist.rs",
            "minify.rs",
        ] {
            assert_eq!(withhold_reason(path, false), None, "{path}");
        }
    }

    // ── rendering ─────────────────────────────────────────────────

    #[test]
    fn a_staged_secret_never_reaches_the_prompt() {
        let files = [
            file(".env", "+DATABASE_URL=postgres://user:hunter2@host/db\n"),
            file("src/main.rs", "+fn main() {}\n"),
        ];
        let out = render_files(&files, 40_000);
        assert!(!out.contains("hunter2"), "{out}");
        assert!(out.contains("[.env: 1 lines changed, content withheld]"));
        assert!(out.contains("+fn main() {}"));
    }

    /// A name says nothing about where the content came from.
    #[test]
    fn lines_taken_out_of_a_secret_file_are_not_shown_in_another() {
        let hunk = "@@ -1 +1 @@\n";
        let files = [
            file(
                ".env",
                &format!("--- a/.env\n+++ /dev/null\n{hunk}-TOKEN=hunter2\n-}}\n"),
            ),
            file(
                "moved.txt",
                &format!("{hunk}+# now here\n+  TOKEN=hunter2\r\n"),
            ),
            file("merged.txt", &format!("@@{hunk}++TOKEN=hunter2\n")),
            // Neither a brace nor a header line makes a file a moved secret.
            file(
                "src/gone.rs",
                &format!("--- a/src/gone.rs\n+++ /dev/null\n{hunk}-fn gone() {{\n"),
            ),
            file("src/main.rs", &format!("{hunk}+fn main() {{\n+}}\n")),
        ];
        let secret = Some(Withheld::Secret);
        assert_eq!(withheld_files(&files), [secret, secret, secret, None, None]);
        assert!(!render_files(&files, 40_000).contains("hunter2"));
    }

    /// A lockfile bump early in path order used to fill the whole budget
    /// before any source file was reached.
    #[test]
    fn a_lockfile_cannot_crowd_out_the_source() {
        let lock = format!("{}\n", "+checksum = \"abc\"\n".repeat(10_000));
        let files = [
            file("Cargo.lock", &lock),
            file("src/lib.rs", "+pub fn added() {}\n"),
        ];
        let out = render_files(&files, 1_000);
        assert!(out.contains("+pub fn added() {}"));
        assert!(out.contains("[Cargo.lock: 10000 lines changed, lockfile, content omitted]"));
        assert!(!out.contains("checksum"));
    }

    #[test]
    fn small_files_go_in_whole_and_the_largest_takes_what_is_left() {
        let big = "+x\n".repeat(5_000);
        let files = [
            file("big.rs", &big),
            file("a.rs", "+a\n"),
            file("b.rs", "+b\n"),
        ];
        let out = render_files(&files, 2_000);
        assert!(out.contains("+a\n") && out.contains("+b\n"));
        assert!(out.contains("[big.rs: diff truncated, showing"));
        assert!(
            out.len() <= 2_000 + TRUNCATION_NOTE_RESERVE,
            "{}",
            out.len()
        );
        // The original order is kept.
        assert!(out.find("big.rs").unwrap() < out.find("+a").unwrap());
    }

    #[test]
    fn shares_never_exceed_the_budget_and_fill_it_when_needed() {
        let shares = fair_shares(&[10, 1_000, 20, 1_000], 530);
        assert_eq!(shares, vec![10, 250, 20, 250]);
        assert_eq!(fair_shares(&[5, 6], 1_000), vec![5, 6]);
        assert!(fair_shares(&[], 100).is_empty());
    }

    #[test]
    fn truncation_never_splits_a_character() {
        let files = [file("a.rs", &format!("+{}\n", "é".repeat(2_000)))];
        let out = render_files(&files, 500);
        assert!(out.is_char_boundary(out.len()));
    }

    // ── parsing git's output ──────────────────────────────────────

    #[test]
    fn unified_output_splits_into_a_preamble_and_files() {
        let text = "commit abc\nAuthor: x\n\n    msg\n\n\
                    diff --git a/.env b/.env\nindex 1..2\n--- a/.env\n+++ b/.env\n@@ -1 +1 @@\n-A=1\n+A=2\n\
                    diff --git a/src/x.rs b/src/x.rs\n--- a/src/x.rs\n+++ b/src/x.rs\n@@ -0,0 +1 @@\n+fn x() {}\n";
        let (preamble, files) = split_unified_diff(text);
        assert!(preamble.starts_with("commit abc"));
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, ".env");
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        assert_eq!(files[1].path, "src/x.rs");
        assert!(files[1].patch.starts_with("diff --git"));
    }

    /// Git prints conflicted files as `diff --cc`, before or after the others.
    #[test]
    fn a_combined_diff_is_a_file_of_its_own() {
        let env = "diff --cc app/.env\nindex 1,2..0\n--- a/app/.env\n+++ b/app/.env\n\
                   @@@ -1,1 -1,1 +1,5 @@@\n++<<<<<<< HEAD\n +A=hunter2\n++=======\n+ A=hunter3\n++>>>>>>> side\n";
        let source =
            "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -0,0 +1 @@\n+fn x() {}\n";
        for text in [format!("{env}{source}"), format!("{source}{env}")] {
            let (preamble, files) = split_unified_diff(&text);
            assert_eq!(preamble, "");
            assert_eq!(files.len(), 2);
            let out = render_files(&files, 40_000);
            assert!(!out.contains("hunter"), "{out}");
            assert!(out.contains("[app/.env: 5 lines changed, content withheld]"));
            assert!(out.contains("+fn x() {}"));
        }
    }

    #[test]
    fn a_quoted_path_with_spaces_is_recovered() {
        let (_, files) = split_unified_diff("diff --git \"a/my file.txt\" \"b/my file.txt\"\n+x\n");
        assert_eq!(files[0].path, "my file.txt");
    }
}
