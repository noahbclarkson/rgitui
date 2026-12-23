//! Asking for a folder: with the system's dialog, or as a typed path.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::SharedString;

/// What came of asking for a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FolderPick {
    Picked(PathBuf),
    Cancelled,
    /// The system has no folder dialog to show, as on a Linux desktop with
    /// neither a file chooser portal nor zenity.
    Unavailable,
}

/// The least time a person takes to see a dialog and dismiss it.
const FASTEST_DISMISSAL: Duration = Duration::from_millis(400);

/// Shows the system's folder dialog, titled `title`.
pub(crate) async fn pick_folder(title: SharedString) -> FolderPick {
    let asked = Instant::now();
    let picked = rfd::AsyncFileDialog::new()
        .set_title(title.to_string())
        .pick_folder()
        .await
        .map(|handle| handle.path().to_path_buf());
    outcome(picked, asked.elapsed())
}

/// `rfd` gives the same answer for a dialog that was dismissed and for one
/// that never opened; only the second can come back at once.
fn outcome(picked: Option<PathBuf>, took: Duration) -> FolderPick {
    match picked {
        Some(path) => FolderPick::Picked(path),
        None if took < FASTEST_DISMISSAL => FolderPick::Unavailable,
        None => FolderPick::Cancelled,
    }
}

/// The path typed into a field, with a leading `~` standing for the home
/// directory as it does in a shell.
pub(crate) fn typed_path(text: &str) -> PathBuf {
    expand_home(text.trim(), dirs::home_dir().as_deref())
}

fn expand_home(text: &str, home: Option<&Path>) -> PathBuf {
    let rest = text
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]));
    match (rest, home) {
        (Some(rest), Some(home)) => {
            home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
        }
        _ => PathBuf::from(text),
    }
}

/// `path` taken from `base` when it is relative, with every `.` and `..`
/// worked out.
pub(crate) fn resolve_from(base: &Path, path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in base.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_that_never_opened_is_not_a_cancelled_one() {
        let slow = Duration::from_secs(2);
        assert_eq!(outcome(None, slow), FolderPick::Cancelled);
        assert_eq!(outcome(None, Duration::ZERO), FolderPick::Unavailable);
        assert_eq!(
            outcome(Some("/src".into()), Duration::ZERO),
            FolderPick::Picked("/src".into())
        );
    }

    #[test]
    fn a_tilde_is_the_home_directory() {
        let home = Path::new("/home/me");
        let expand = |text| expand_home(text, Some(home));
        assert_eq!(expand("~"), home);
        assert_eq!(expand("~/src/app"), home.join("src/app"));
        // Another user's home, which only a shell can look up, and a name.
        assert_eq!(expand("~root/app"), Path::new("~root/app"));
        assert_eq!(expand("/srv/~app"), Path::new("/srv/~app"));
    }

    #[test]
    fn a_relative_path_is_taken_from_the_base() {
        let base = Path::new("/src/app");
        let resolve = |path: &str| resolve_from(base, Path::new(path));
        assert_eq!(resolve("../app-topic"), Path::new("/src/app-topic"));
        assert_eq!(resolve("./wt/../topic"), Path::new("/src/app/topic"));
        assert_eq!(resolve("/tmp/topic"), Path::new("/tmp/topic"));
    }
}
