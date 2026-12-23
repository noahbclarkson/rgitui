//! Adding a path to a checkout's `.gitignore`.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context as _, Result};

/// The `.gitignore` line that matches `path` and nothing else. `path` is
/// relative to the top of the checkout; a folder ends in a slash.
fn ignore_pattern(path: &str) -> String {
    let mut pattern = String::from("/");
    for character in path.chars() {
        match character {
            '*' | '?' | '[' => pattern.extend(['\\', character]),
            // Windows separates folders with a backslash; everywhere else it is
            // part of the name.
            '\\' if cfg!(windows) => pattern.push('/'),
            '\\' => pattern.push_str("\\\\"),
            _ => pattern.push(character),
        }
    }
    // Git drops spaces at the end of a line unless the last is escaped.
    if pattern.ends_with(' ') {
        pattern.pop();
        pattern.push_str("\\ ");
    }
    pattern
}

/// `content` with `pattern` on a line of its own, or `None` when it already
/// has it. Follows the file's line endings.
fn with_pattern(content: &str, pattern: &str) -> Option<String> {
    if content.lines().any(|line| line == pattern) {
        return None;
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut content = content.to_string();
    if !content.is_empty() && !content.ends_with('\n') {
        content.push_str(newline);
    }
    content.push_str(pattern);
    content.push_str(newline);
    Some(content)
}

/// Add `path` to the `.gitignore` at the top of `worktree`, creating the file
/// when there is none.
pub(super) fn ignore_path_in(worktree: &Path, path: &str) -> Result<()> {
    let file = worktree.join(".gitignore");
    let content = match std::fs::read_to_string(&file) {
        Ok(content) => content,
        Err(cause) if cause.kind() == ErrorKind::NotFound => String::new(),
        Err(cause) => return Err(cause).with_context(|| format!("Reading {}", file.display())),
    };
    if let Some(content) = with_pattern(&content, &ignore_pattern(path)) {
        std::fs::write(&file, content).with_context(|| format!("Writing {}", file.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::Repository;

    #[test]
    fn a_line_is_added_once_and_keeps_the_files_line_endings() {
        assert_eq!(with_pattern("", "/a").as_deref(), Some("/a\n"));
        assert_eq!(with_pattern("/b", "/a").as_deref(), Some("/b\n/a\n"));
        assert_eq!(
            with_pattern("/b\r\n", "/a").as_deref(),
            Some("/b\r\n/a\r\n")
        );
        assert_eq!(with_pattern("/b\n/a\n", "/a"), None);
    }

    #[test]
    fn what_a_pattern_would_read_as_special_is_escaped() {
        assert_eq!(ignore_pattern("src/a.rs"), "/src/a.rs");
        assert_eq!(ignore_pattern("a*b?.txt"), "/a\\*b\\?.txt");
        assert_eq!(ignore_pattern("notes  "), "/notes \\ ");
    }

    #[test]
    fn only_the_path_itself_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        ignore_path_in(dir.path(), "pages/[id].tsx").unwrap();
        ignore_path_in(dir.path(), "#todo").unwrap();
        ignore_path_in(dir.path(), "build/").unwrap();
        ignore_path_in(dir.path(), "build/").unwrap();

        let ignored = |path: &str| repo.status_should_ignore(Path::new(path)).unwrap();
        assert!(ignored("pages/[id].tsx"));
        assert!(!ignored("pages/i.tsx"));
        assert!(!ignored("other/pages/[id].tsx"));
        assert!(ignored("#todo"));
        assert!(ignored("build/out.o"));
        assert!(!ignored("src/build.rs"));
        let content = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(content.lines().count(), 3);
    }
}
