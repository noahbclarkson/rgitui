//! Git grep — global content search.

use anyhow::{Context as _, Result};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use std::path::{Path, PathBuf};

use super::GitProject;
use crate::types::SearchResult;

impl GitProject {
    /// Run `git grep` synchronously.
    pub fn git_grep(&self, pattern: &str) -> Result<Vec<SearchResult>> {
        git_grep(self.repo_path(), pattern)
    }

    /// Run `git grep` asynchronously.
    pub fn git_grep_async(
        &self,
        pattern: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<SearchResult>>> {
        let repo_path = self.repo_path().to_path_buf();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .spawn(async move { git_grep(&repo_path, &pattern) })
                .await
        })
    }
}

/// Run `git grep` in the given repository.
pub fn git_grep(repo_path: &Path, pattern: &str) -> Result<Vec<SearchResult>> {
    let output = super::git_command()
        .current_dir(repo_path)
        // `-z` separates path, line number and content with NUL, the one
        // byte neither a path nor a line of text contains. `-e` keeps a pattern
        // starting with `-` from being parsed as an option (searching for "-v"
        // or "-f/etc/passwd" would otherwise change what the command does); the
        // trailing `--` closes the empty pathspec list.
        .args(["grep", "-n", "-z", "-e", pattern, "--"])
        .output()
        .context("Failed to execute git grep")?;

    if !output.status.success() {
        // Exit code 1 means "no matches" — not an error, return empty.
        if output.status.code() == Some(1) {
            return Ok(Vec::new());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git grep failed: {}", stderr.trim());
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let results = parse_grep_output(&raw);
    Ok(results)
}

/// Parses `git grep -n -z` output: one match per line, as
/// `path NUL line-number NUL content`.
///
/// `-z` is what makes this unambiguous. Without it the three fields are joined
/// by colons, and both a path and a matched line can contain colons of their
/// own — `port: 8080: open`, a timestamp, a URL — so no amount of guessing at
/// which colon is the separator gets every line right. A NUL cannot appear in
/// either.
///
/// Lines that are not a match are skipped rather than guessed at: with no NUL
/// in them they are notices such as `Binary file assets/logo.png matches`.
fn parse_grep_output(raw: &str) -> Vec<SearchResult> {
    raw.split('\n')
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let path = fields.next()?;
            let line_number = fields.next()?.parse::<usize>().ok()?;
            let content = fields.next()?;
            Some(SearchResult {
                path: PathBuf::from(path),
                line_number,
                content: content.strip_suffix('\r').unwrap_or(content).to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn parsed(raw: &str) -> Vec<(String, usize, String)> {
        parse_grep_output(raw)
            .into_iter()
            .map(|result| {
                (
                    result.path.to_string_lossy().into_owned(),
                    result.line_number,
                    result.content,
                )
            })
            .collect()
    }

    fn row(path: &str, line_number: usize, content: &str) -> (String, usize, String) {
        (path.to_string(), line_number, content.to_string())
    }

    #[test]
    fn parses_one_match_per_line() {
        assert_eq!(
            parsed("a.rs\x001\x00first\nb.rs\x002\x00second\nc.rs\x003\x00third\n"),
            vec![
                row("a.rs", 1, "first"),
                row("b.rs", 2, "second"),
                row("c.rs", 3, "third"),
            ]
        );
    }

    /// The cases the colon-separated format could not tell apart: content
    /// whose colons look like a line-number field.
    #[test]
    fn colons_in_the_matched_line_stay_in_the_content() {
        assert_eq!(
            parsed(concat!(
                "config.rs\x003\x00let cfg = Config { port: 8080, host: \"localhost\" };\n",
                "notes.md\x007\x00visit https://example.com:8443/docs for more\n",
                "log.txt\x0012\x0009:30:45 started\n",
                "ports.txt\x004\x00port: 8080: open\n",
            )),
            vec![
                row(
                    "config.rs",
                    3,
                    "let cfg = Config { port: 8080, host: \"localhost\" };"
                ),
                row(
                    "notes.md",
                    7,
                    "visit https://example.com:8443/docs for more"
                ),
                row("log.txt", 12, "09:30:45 started"),
                row("ports.txt", 4, "port: 8080: open"),
            ]
        );
    }

    #[test]
    fn colons_in_the_path_stay_in_the_path() {
        assert_eq!(
            parsed("src/foo:bar.rs\x005\x00let x = 1;\na:b:c\x0042\x00hello world\n"),
            vec![
                row("src/foo:bar.rs", 5, "let x = 1;"),
                row("a:b:c", 42, "hello world"),
            ]
        );
    }

    #[test]
    fn a_match_on_an_empty_line_has_empty_content() {
        assert_eq!(parsed("main.rs\x005\x00\n"), vec![row("main.rs", 5, "")]);
    }

    #[test]
    fn a_carriage_return_before_the_newline_is_not_content() {
        assert_eq!(
            parsed("main.rs\x005\x00let x = 1;\r\n"),
            vec![row("main.rs", 5, "let x = 1;")]
        );
    }

    #[test]
    fn lines_that_are_not_matches_are_skipped() {
        assert_eq!(
            parsed(concat!(
                "Binary file assets/logo.png matches\n",
                "main.rs\x00not-a-number\x00content\n",
                "main.rs\x005\n",
                "\n",
                "ok.rs\x001\x00kept\n",
            )),
            vec![row("ok.rs", 1, "kept")]
        );
    }

    /// End to end against real git, on the lines the old colon-splitting got
    /// wrong.
    #[test]
    fn git_grep_keeps_colon_heavy_lines_intact() {
        let repo = TempRepo::init();
        repo.commit_file(
            "ports.txt",
            "port: 8080: open\nstarted at 09:30:45: ok\n",
            "initial\n",
        );

        let results = git_grep(repo.path(), "8080").unwrap();
        assert_eq!(results.len(), 1, "got {results:?}");
        assert_eq!(results[0].path, std::path::PathBuf::from("ports.txt"));
        assert_eq!(results[0].line_number, 1);
        assert_eq!(results[0].content, "port: 8080: open");

        let results = git_grep(repo.path(), "started").unwrap();
        assert_eq!(results.len(), 1, "got {results:?}");
        assert_eq!(results[0].line_number, 2);
        assert_eq!(results[0].content, "started at 09:30:45: ok");
    }

    fn make_test_repo() -> TempRepo {
        let repo = TempRepo::init();
        repo.write_file("hello.rs", "fn main() {\n    println!(\"hello\");\n}\n");
        repo.write_file("other.txt", "nothing here\n");
        repo.stage("hello.rs");
        repo.stage("other.txt");
        repo.commit("Initial commit\n");
        repo
    }

    #[test]
    fn git_grep_finds_match() {
        let repo = make_test_repo();
        let results = git_grep(repo.path(), "println").unwrap();
        assert_eq!(results.len(), 1, "expected 1 match, got {:?}", results);
        assert_eq!(
            results[0].line_number, 2,
            "expected line 2, got {}",
            results[0].line_number
        );
        assert!(
            results[0].content.contains("println"),
            "expected 'println' in content, got: {}",
            results[0].content
        );
    }

    #[test]
    fn git_grep_multiple_matches() {
        let repo = make_test_repo();
        let results = git_grep(repo.path(), "fn").unwrap();
        assert_eq!(results.len(), 1, "expected 1 match, got {:?}", results);
    }

    #[test]
    fn git_grep_no_matches() {
        let repo = make_test_repo();
        let results = git_grep(repo.path(), "xyzzy").unwrap();
        assert_eq!(results.len(), 0);
    }

    /// A pattern beginning with `-` must be searched for, not parsed as an
    /// option. Without `-e` these turned into git flags and failed the search.
    #[test]
    fn git_grep_treats_leading_dash_as_a_pattern() {
        let repo = TempRepo::init();
        repo.commit_file("flags.txt", "run with -v for verbose\n", "initial\n");

        let results = git_grep(repo.path(), "-v").unwrap();
        assert_eq!(results.len(), 1, "expected 1 match, got {:?}", results);
        assert!(results[0].content.contains("-v"));

        // An option-shaped pattern with no match is simply "no results", not an
        // error from git rejecting an unknown flag.
        assert_eq!(
            git_grep(repo.path(), "--upload-pack=echo").unwrap().len(),
            0
        );
        assert_eq!(git_grep(repo.path(), "-f/etc/passwd").unwrap().len(), 0);
    }
}
