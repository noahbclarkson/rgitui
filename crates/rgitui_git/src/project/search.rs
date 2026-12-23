//! Git grep — global content search.

use anyhow::{Context as _, Result};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::GitProject;
use crate::types::{SearchResult, SearchResults};

/// The most matches a search returns. Past this the list is no help to anyone
/// reading it, and an unbounded one — a pattern like `e` over a large tree —
/// would hold the whole of git's output in memory.
const MAX_GREP_MATCHES: usize = 5_000;

/// The most matches listed from any one file, so a single generated or
/// minified file cannot fill the whole list.
const MAX_GREP_MATCHES_PER_FILE: usize = 200;

/// How a query is matched. By default it is plain text, and one without
/// capitals matches in any case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// Match the case of the query even when it has no capitals.
    pub match_case: bool,
    pub whole_word: bool,
    /// Read the query as an extended regular expression.
    pub regex: bool,
}

impl SearchOptions {
    /// Whether `query` matches text in any case.
    pub fn ignores_case(&self, query: &str) -> bool {
        !self.match_case && !query.chars().any(char::is_uppercase)
    }

    fn args(&self, query: &str) -> Vec<&'static str> {
        let mut args = vec![if self.regex { "-E" } else { "-F" }];
        if self.ignores_case(query) {
            args.push("-i");
        }
        if self.whole_word {
            args.push("-w");
        }
        args
    }
}

impl GitProject {
    /// Run `git grep` over the checkout at `worktree_path`, on a background
    /// thread.
    pub fn git_grep_async_at(
        &self,
        pattern: String,
        options: SearchOptions,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<SearchResults>> {
        let repo_path = worktree_path.to_path_buf();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .spawn(async move { git_grep(&repo_path, &pattern, options) })
                .await
        })
    }
}

/// Run `git grep` in the given repository, reading its output as it arrives
/// and stopping git once [`MAX_GREP_MATCHES`] matches are in.
///
/// New files git does not track yet are searched too; ignored ones are not.
pub fn git_grep(repo_path: &Path, pattern: &str, options: SearchOptions) -> Result<SearchResults> {
    let mut child = super::git_command()
        .current_dir(repo_path)
        // `-z` separates path, line number and content with NUL, the one
        // byte neither a path nor a line of text contains. `-I` skips binary
        // files, whose "matches" are no line anyone can read. `-e` keeps a
        // pattern starting with `-` from being parsed as an option (searching
        // for "-v" or "-f/etc/passwd" would otherwise change what the command
        // does); the trailing `--` closes the empty pathspec list. The rest
        // undoes what the user's own configuration may add to a line, or take
        // from what is searched.
        .args([
            "grep",
            "-n",
            "-z",
            "-I",
            "--no-color",
            "--no-column",
            "--full-name",
            "--no-recurse-submodules",
            "--untracked",
        ])
        .args(options.args(pattern))
        .args(["-e", pattern, "--"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to execute git grep")?;

    // Drained on its own thread so a chatty stderr can never fill its pipe
    // and stall git while this thread waits on stdout.
    let stderr = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });

    let stdout = child
        .stdout
        .take()
        .context("git grep produced no output stream")?;
    let lines = BufReader::new(stdout)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(&line).into_owned());
    let results = collect_matches(lines, MAX_GREP_MATCHES, MAX_GREP_MATCHES_PER_FILE);

    if results.truncated {
        // Everything wanted is in; the rest of the search is not.
        let _ = child.kill();
        let _ = child.wait();
        return Ok(results);
    }

    let status = child.wait().context("Failed to wait for git grep")?;
    let stderr = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    // Exit code 1 means "no matches", which is not an error.
    if !status.success() && status.code() != Some(1) {
        anyhow::bail!("git grep failed: {}", stderr.trim());
    }
    Ok(results)
}

/// Read `git grep -n -z` output lines into results, keeping at most
/// `per_file` matches from any one file and stopping once `limit` are in.
/// Neither is silent: stopping is reported as `truncated`, and each file with
/// matches left out counts towards `capped_files`, so a list that is missing
/// matches always says so.
fn collect_matches(
    lines: impl Iterator<Item = String>,
    limit: usize,
    per_file: usize,
) -> SearchResults {
    let mut results = SearchResults::default();
    let mut current_file: Option<PathBuf> = None;
    let mut in_current_file = 0;
    for line in lines {
        let Some(found) = parse_grep_line(&line) else {
            continue;
        };
        // git lists a file's matches together, so counting per file needs
        // only the file being read.
        if current_file.as_ref() != Some(&found.path) {
            current_file = Some(found.path.clone());
            in_current_file = 0;
        }
        in_current_file += 1;
        if in_current_file > per_file {
            if in_current_file == per_file + 1 {
                results.capped_files += 1;
            }
            continue;
        }
        if results.matches.len() == limit {
            results.truncated = true;
            break;
        }
        results.matches.push(found);
    }
    results
}

/// Parses one line of `git grep -n -z` output: `path NUL line-number NUL
/// content`.
///
/// `-z` is what makes this unambiguous. Without it the three fields are joined
/// by colons, and both a path and a matched line can contain colons of their
/// own — `port: 8080: open`, a timestamp, a URL — so no amount of guessing at
/// which colon is the separator gets every line right. A NUL cannot appear in
/// either.
///
/// A line that is not a match is skipped rather than guessed at: with no NUL in
/// it, it is a notice such as `Binary file assets/logo.png matches`.
fn parse_grep_line(line: &str) -> Option<SearchResult> {
    let mut fields = line.splitn(3, '\0');
    let path = fields.next()?;
    let line_number = fields.next()?.parse::<usize>().ok()?;
    let content = fields.next()?;
    Some(SearchResult {
        path: PathBuf::from(path),
        line_number,
        content: content.strip_suffix('\r').unwrap_or(content).to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn lines(raw: &str) -> impl Iterator<Item = String> + '_ {
        raw.split('\n').map(str::to_string)
    }

    fn parsed(raw: &str) -> Vec<(String, usize, String)> {
        collect_matches(lines(raw), usize::MAX, usize::MAX)
            .matches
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

    fn grep(repo: &TempRepo, pattern: &str) -> Result<SearchResults> {
        git_grep(repo.path(), pattern, SearchOptions::default())
    }

    /// The lines `query` finds in a file with one of `text` on each.
    fn found(text: &str, query: &str, options: SearchOptions) -> Vec<String> {
        let repo = TempRepo::init();
        repo.commit_file("text.txt", text, "add");
        git_grep(repo.path(), query, options)
            .unwrap()
            .matches
            .into_iter()
            .map(|found| found.content)
            .collect()
    }

    #[test]
    fn a_query_is_plain_text_unless_asked_otherwise() {
        let text = "foo.bar[0]\nfooxbar0\n";
        let plain = SearchOptions::default();
        assert_eq!(found(text, "foo.bar[0]", plain), ["foo.bar[0]"]);
        let regex = SearchOptions {
            regex: true,
            ..plain
        };
        assert_eq!(found(text, "foo.bar[0]", regex), ["fooxbar0"]);
    }

    #[test]
    fn a_lower_case_query_matches_any_case() {
        let text = "TODO one\ntodo two\n";
        let smart = SearchOptions::default();
        assert_eq!(found(text, "todo", smart).len(), 2);
        assert_eq!(found(text, "TODO", smart), ["TODO one"]);
        let exact = SearchOptions {
            match_case: true,
            ..smart
        };
        assert_eq!(found(text, "todo", exact), ["todo two"]);
    }

    #[test]
    fn whole_word_leaves_out_parts_of_words() {
        let options = SearchOptions {
            whole_word: true,
            ..SearchOptions::default()
        };
        assert_eq!(found("scale\nscaled\n", "scale", options), ["scale"]);
    }

    #[test]
    fn new_files_are_searched_and_ignored_ones_are_not() {
        let repo = TempRepo::init();
        repo.commit_file(".gitignore", "ignored.txt\n", "ignore");
        repo.write_file("new.txt", "needle\n");
        repo.write_file("ignored.txt", "needle\n");
        let paths: Vec<_> = grep(&repo, "needle")
            .unwrap()
            .matches
            .into_iter()
            .map(|found| found.path)
            .collect();
        assert_eq!(paths, [PathBuf::from("new.txt")]);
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

        let results = grep(&repo, "8080").unwrap().matches;
        assert_eq!(results.len(), 1, "got {results:?}");
        assert_eq!(results[0].path, std::path::PathBuf::from("ports.txt"));
        assert_eq!(results[0].line_number, 1);
        assert_eq!(results[0].content, "port: 8080: open");

        let results = grep(&repo, "started").unwrap().matches;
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
        let results = grep(&repo, "println").unwrap().matches;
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
        let results = grep(&repo, "fn").unwrap().matches;
        assert_eq!(results.len(), 1, "expected 1 match, got {:?}", results);
    }

    #[test]
    fn git_grep_no_matches() {
        let repo = make_test_repo();
        let results = grep(&repo, "xyzzy").unwrap().matches;
        assert_eq!(results.len(), 0);
    }

    /// A pattern beginning with `-` must be searched for, not parsed as an
    /// option. Without `-e` these turned into git flags and failed the search.
    #[test]
    fn git_grep_treats_leading_dash_as_a_pattern() {
        let repo = TempRepo::init();
        repo.commit_file("flags.txt", "run with -v for verbose\n", "initial\n");

        let results = grep(&repo, "-v").unwrap().matches;
        assert_eq!(results.len(), 1, "expected 1 match, got {:?}", results);
        assert!(results[0].content.contains("-v"));

        // An option-shaped pattern with no match is simply "no results", not an
        // error from git rejecting an unknown flag.
        assert_eq!(grep(&repo, "--upload-pack=echo").unwrap().matches.len(), 0);
        assert_eq!(grep(&repo, "-f/etc/passwd").unwrap().matches.len(), 0);
    }

    /// `color.ui=always` put escape codes around the path, which then opened
    /// nothing, and `grep.column` a number in front of the text.
    #[test]
    fn the_users_grep_configuration_does_not_change_the_results() {
        let repo = TempRepo::init();
        repo.commit_file("src/a.rs", "let needle = 1;\n", "initial\n");
        let mut config = repo.repo().config().unwrap();
        for (key, value) in [
            ("color.ui", "always"),
            ("grep.column", "true"),
            ("grep.fullName", "false"),
        ] {
            config.set_str(key, value).unwrap();
        }

        let results = grep(&repo, "needle").unwrap().matches;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].path, PathBuf::from("src/a.rs"));
        assert_eq!(results[0].line_number, 1);
        assert_eq!(results[0].content, "let needle = 1;");
    }

    #[test]
    fn the_search_stops_at_its_limit_and_says_so() {
        let raw: String = (1..=10)
            .map(|line| format!("file{line}.rs\x00{line}\x00match\n"))
            .collect();
        let results = collect_matches(lines(&raw), 4, usize::MAX);
        assert_eq!(results.matches.len(), 4);
        assert!(results.truncated);

        let exact = collect_matches(lines(&raw), 10, usize::MAX);
        assert_eq!(exact.matches.len(), 10);
        assert!(!exact.truncated, "nothing was left out");
    }

    #[test]
    fn one_file_cannot_fill_the_list() {
        let mut raw: String = (1..=50)
            .map(|line| format!("generated.js\x00{line}\x00match\n"))
            .collect();
        raw.push_str("other.rs\x001\x00match\n");
        let results = collect_matches(lines(&raw), 100, 3);
        let from_generated = results
            .matches
            .iter()
            .filter(|found| found.path == Path::new("generated.js"))
            .count();
        assert_eq!(from_generated, 3);
        assert!(results
            .matches
            .iter()
            .any(|found| found.path == Path::new("other.rs")));
        assert_eq!(results.capped_files, 1);
        assert!(!results.truncated, "the search itself ran to the end");
    }

    /// A file's matches past the cap are left out, and the results say so
    /// even when nothing else was: 47 missing matches must not read as a
    /// complete search.
    #[test]
    fn matches_left_out_of_a_file_are_reported() {
        let only: String = (1..=50)
            .map(|line| format!("generated.js\x00{line}\x00match\n"))
            .collect();
        let results = collect_matches(lines(&only), 100, 3);
        assert_eq!(results.matches.len(), 3);
        assert_eq!(results.capped_files, 1);

        let exact: String = (1..=3)
            .map(|line| format!("small.rs\x00{line}\x00match\n"))
            .collect();
        let results = collect_matches(lines(&exact), 100, 3);
        assert_eq!(results.matches.len(), 3);
        assert_eq!(results.capped_files, 0, "a file at the cap lost nothing");

        let two: String = ["a.js", "b.js"]
            .iter()
            .flat_map(|file| (1..=9).map(move |line| format!("{file}\x00{line}\x00match\n")))
            .collect();
        assert_eq!(collect_matches(lines(&two), 100, 3).capped_files, 2);
    }

    #[test]
    fn binary_files_are_not_searched() {
        let repo = TempRepo::init();
        repo.write_file_bytes("blob.bin", b"needle\0\x01\x02");
        repo.write_file("text.txt", "needle\n");
        repo.stage("blob.bin");
        repo.stage("text.txt");
        repo.commit("initial");

        let results = grep(&repo, "needle").unwrap();
        assert_eq!(results.matches.len(), 1, "got {results:?}");
        assert_eq!(results.matches[0].path, PathBuf::from("text.txt"));
    }
}
