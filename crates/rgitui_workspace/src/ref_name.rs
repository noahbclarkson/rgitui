//! Checking a branch or tag name as the user types it.
//!
//! The create-branch, create-tag, rename-branch and branch-from-stash dialogs
//! each carried their own copy of these rules with their own wording, so the
//! same mistake read differently depending on which dialog caught it. They share
//! this one now, and the problem is a typed value translated where it is drawn,
//! so it follows the active language.

use gpui::SharedString;
use rgitui_i18n::t;

/// Why a name cannot be used for a branch or a tag.
///
/// A subset of `git check-ref-format`: the rules a person is likely to break by
/// typing, each reported in a way that says what to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefNameError {
    Empty,
    Whitespace,
    LeadingDotOrDash,
    LeadingSlash,
    /// A part after a slash starts with a dot, as in `feature/.hidden`.
    PartStartsWithDot,
    /// A part before a slash ends in `.lock`, as in `a.lock/b`.
    PartEndsWithLock,
    TrailingDotOrSlash,
    DoubleDot,
    DoubleSlash,
    /// One of the characters git reserves for revision syntax or globbing.
    Forbidden(char),
    ControlCharacter,
    AtBrace,
    LoneAt,
    LockSuffix,
}

impl RefNameError {
    /// The problem as a sentence in the active language.
    pub(crate) fn message(self) -> SharedString {
        match self {
            Self::Empty => t!("ref_name.empty"),
            Self::Whitespace => t!("ref_name.whitespace"),
            Self::LeadingDotOrDash => t!("ref_name.leading"),
            Self::LeadingSlash => t!("ref_name.leading_slash"),
            Self::PartStartsWithDot => t!("ref_name.part_dot"),
            Self::PartEndsWithLock => t!("ref_name.part_lock"),
            Self::TrailingDotOrSlash => t!("ref_name.trailing"),
            Self::DoubleDot => t!("ref_name.double_dot"),
            Self::DoubleSlash => t!("ref_name.double_slash"),
            Self::Forbidden(character) => {
                t!("ref_name.forbidden", character = character.to_string())
            }
            Self::ControlCharacter => t!("ref_name.control"),
            Self::AtBrace => t!("ref_name.at_brace"),
            Self::LoneAt => t!("ref_name.lone_at"),
            Self::LockSuffix => t!("ref_name.lock_suffix"),
        }
    }
}

/// Characters git does not allow anywhere in a ref name.
const FORBIDDEN: &[char] = &['~', '^', ':', '\\', '?', '*', '['];

/// Checks `name` against the ref-name rules, reporting the first one broken.
pub(crate) fn validate_ref_name(name: &str) -> Result<(), RefNameError> {
    if name.is_empty() {
        return Err(RefNameError::Empty);
    }
    if name.chars().any(char::is_whitespace) {
        return Err(RefNameError::Whitespace);
    }
    if name.chars().any(char::is_control) {
        return Err(RefNameError::ControlCharacter);
    }
    if name.starts_with('.') || name.starts_with('-') {
        return Err(RefNameError::LeadingDotOrDash);
    }
    if name.starts_with('/') {
        return Err(RefNameError::LeadingSlash);
    }
    if name.ends_with(".lock") {
        return Err(RefNameError::LockSuffix);
    }
    // Git applies the dot and `.lock` rules to every part between slashes.
    if name.contains("/.") && !name.contains("/..") && !name.ends_with("/.") {
        return Err(RefNameError::PartStartsWithDot);
    }
    if name.contains(".lock/") {
        return Err(RefNameError::PartEndsWithLock);
    }
    if name.ends_with('.') || name.ends_with('/') {
        return Err(RefNameError::TrailingDotOrSlash);
    }
    if name.contains("..") {
        return Err(RefNameError::DoubleDot);
    }
    if name.contains("//") {
        return Err(RefNameError::DoubleSlash);
    }
    if let Some(character) = name.chars().find(|c| FORBIDDEN.contains(c)) {
        return Err(RefNameError::Forbidden(character));
    }
    if name.contains("@{") {
        return Err(RefNameError::AtBrace);
    }
    if name == "@" {
        return Err(RefNameError::LoneAt);
    }
    Ok(())
}

/// What kind of ref a dialog is naming, for the "already exists" message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefKind {
    Branch,
    Tag,
}

/// Why a name cannot be used: it breaks the ref rules, or a ref of the same
/// kind already has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NameProblem {
    Invalid(RefNameError),
    /// Carries the existing ref's name as written, which can differ in case
    /// from what was typed.
    Taken(RefKind, String),
}

impl NameProblem {
    /// The problem as a sentence in the active language.
    pub(crate) fn message(&self) -> SharedString {
        match self {
            Self::Invalid(error) => error.message(),
            Self::Taken(RefKind::Branch, name) => {
                t!("ref_name.branch_exists", name = name.clone())
            }
            Self::Taken(RefKind::Tag, name) => t!("ref_name.tag_exists", name = name.clone()),
        }
    }
}

/// Whether two ref names would be the same ref. On Windows and macOS the
/// default file systems ignore case, so git cannot create `Main` beside
/// `main` there and the check has to ignore case too.
pub(crate) fn same_ref(a: &str, b: &str) -> bool {
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Checks `name` for a new ref of `kind` among the `existing` names of that
/// kind, reporting the first problem.
pub(crate) fn check_name(
    name: &str,
    kind: RefKind,
    existing: &[String],
) -> Result<(), NameProblem> {
    validate_ref_name(name).map_err(NameProblem::Invalid)?;
    match existing.iter().find(|taken| same_ref(taken, name)) {
        Some(taken) => Err(NameProblem::Taken(kind, taken.clone())),
        None => Ok(()),
    }
}

/// The problem to show under a name field while the user is typing.
///
/// An empty field is not reported: the user has not typed anything wrong yet,
/// and the disabled primary button already says the dialog cannot be submitted.
/// Nor is a problem that typing on resolves: `feature/` is on its way to
/// `feature/login` and `v1.` to `v1.2`, so a trailing `/` or `.` (or a lone
/// `@`) waits until the user submits.
pub(crate) fn live_problem(name: &str, kind: RefKind, existing: &[String]) -> Option<NameProblem> {
    if name.is_empty() {
        return None;
    }
    match check_name(name, kind, existing) {
        Err(NameProblem::Invalid(RefNameError::TrailingDotOrSlash | RefNameError::LoneAt)) => None,
        result => result.err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_accepted() {
        for name in [
            "main",
            "feature/test",
            "v1.0.0",
            "branch_name",
            "a",
            "foo-bar",
            "foo.bar",
            "user@host",
            "中文",
        ] {
            assert_eq!(validate_ref_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn each_rule_reports_its_own_problem() {
        let cases = [
            ("", RefNameError::Empty),
            ("branch name", RefNameError::Whitespace),
            ("tab\tname", RefNameError::Whitespace),
            ("line\nbreak", RefNameError::Whitespace),
            (".name", RefNameError::LeadingDotOrDash),
            ("-name", RefNameError::LeadingDotOrDash),
            ("name.", RefNameError::TrailingDotOrSlash),
            ("name/", RefNameError::TrailingDotOrSlash),
            ("na..me", RefNameError::DoubleDot),
            ("na//me", RefNameError::DoubleSlash),
            ("na~me", RefNameError::Forbidden('~')),
            ("na^me", RefNameError::Forbidden('^')),
            ("na:me", RefNameError::Forbidden(':')),
            ("na\\me", RefNameError::Forbidden('\\')),
            ("na?me", RefNameError::Forbidden('?')),
            ("na*me", RefNameError::Forbidden('*')),
            ("na[me", RefNameError::Forbidden('[')),
            ("na\x7fme", RefNameError::ControlCharacter),
            ("na\0me", RefNameError::ControlCharacter),
            ("na@{me", RefNameError::AtBrace),
            ("@", RefNameError::LoneAt),
            ("name.lock", RefNameError::LockSuffix),
            ("/name", RefNameError::LeadingSlash),
            ("feature/.hidden", RefNameError::PartStartsWithDot),
            ("a.lock/b", RefNameError::PartEndsWithLock),
            ("feature/..", RefNameError::TrailingDotOrSlash),
            ("feature/../x", RefNameError::DoubleDot),
        ];
        for (name, expected) in cases {
            assert_eq!(validate_ref_name(name), Err(expected), "{name:?}");
        }
    }

    /// A pasted name with a trailing newline is reported as whitespace, which
    /// is what the user can see and fix, rather than as a control character.
    #[test]
    fn a_pasted_newline_reads_as_whitespace() {
        assert_eq!(
            validate_ref_name("feature\n"),
            Err(RefNameError::Whitespace)
        );
    }

    #[test]
    fn an_empty_field_shows_no_live_problem() {
        let none: [String; 0] = [];
        assert_eq!(live_problem("", RefKind::Branch, &none), None);
        assert_eq!(
            live_problem("a b", RefKind::Branch, &none),
            Some(NameProblem::Invalid(RefNameError::Whitespace))
        );
        assert_eq!(live_problem("ok", RefKind::Branch, &none), None);
    }

    #[test]
    fn a_name_still_being_typed_is_not_reported_until_submit() {
        let none: [String; 0] = [];
        for partial in ["feature/", "v1.", "@"] {
            assert_eq!(
                live_problem(partial, RefKind::Branch, &none),
                None,
                "{partial}"
            );
            assert!(
                check_name(partial, RefKind::Branch, &none).is_err(),
                "{partial}"
            );
        }
        assert_eq!(
            live_problem("feature//x", RefKind::Branch, &none),
            Some(NameProblem::Invalid(RefNameError::DoubleSlash)),
            "a mistake typing cannot undo is shown at once"
        );
    }

    #[test]
    fn a_name_another_ref_has_is_taken() {
        let branches = vec!["main".to_string(), "feat/x".to_string()];
        assert_eq!(
            check_name("main", RefKind::Branch, &branches),
            Err(NameProblem::Taken(RefKind::Branch, "main".to_string()))
        );
        assert_eq!(check_name("feat/y", RefKind::Branch, &branches), Ok(()));
        // A rule broken by the name is reported before any clash.
        assert_eq!(
            check_name("main.lock", RefKind::Branch, &branches),
            Err(NameProblem::Invalid(RefNameError::LockSuffix))
        );
    }

    #[test]
    fn a_clash_that_differs_only_in_case_follows_the_file_system() {
        let tags = vec!["v1.0".to_string()];
        let result = check_name("V1.0", RefKind::Tag, &tags);
        if cfg!(any(target_os = "windows", target_os = "macos")) {
            assert_eq!(
                result,
                Err(NameProblem::Taken(RefKind::Tag, "v1.0".to_string()))
            );
        } else {
            assert_eq!(result, Ok(()));
        }
    }

    #[test]
    fn a_clash_names_the_existing_ref() {
        let message = NameProblem::Taken(RefKind::Branch, "main".to_string()).message();
        assert!(message.contains("main"), "{message}");
    }

    #[test]
    fn every_problem_has_a_message() {
        for error in [
            RefNameError::Empty,
            RefNameError::Whitespace,
            RefNameError::LeadingDotOrDash,
            RefNameError::TrailingDotOrSlash,
            RefNameError::DoubleDot,
            RefNameError::DoubleSlash,
            RefNameError::Forbidden('~'),
            RefNameError::ControlCharacter,
            RefNameError::AtBrace,
            RefNameError::LoneAt,
            RefNameError::LockSuffix,
        ] {
            assert!(!error.message().is_empty(), "{error:?}");
        }
        assert!(RefNameError::Forbidden('~').message().contains('~'));
    }
}
