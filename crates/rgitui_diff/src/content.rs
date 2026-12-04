//! What the viewer can show of a file besides its line changes, and how it
//! asks for the bytes.
//!
//! The viewer never reads the repository itself: it raises a
//! [`ContentRequest`] and the workspace, which knows which repository and
//! worktree the tab is on, answers with [`crate::DiffViewer::set_content`].
//! Everything derived from those bytes — highlighted rows, Markdown blocks,
//! decoded images — is prepared off the UI thread and dropped when the viewer
//! moves to another file.

use std::path::{Path, PathBuf};

use gpui::SharedString;
use rgitui_git::{FileChangeKind, FileRevision};
use rgitui_i18n::t;

use crate::DiffSource;

/// The largest text file the whole-file and Markdown views read, per side.
/// A file past this stays a diff.
pub const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;

/// The largest encoded image the image view reads, per side.
pub const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// How the viewer presents a file, decided from its name alone so the choice
/// is made before any bytes arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// Lines of text, shown as source.
    Text,
    /// Text that can also be shown rendered.
    Markdown,
    /// A picture the viewer can decode.
    Image(ImageKind),
}

/// The image formats the viewer decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Ico,
    Svg,
}

impl ImageKind {
    /// The name shown beside an image's dimensions.
    pub fn label(self) -> &'static str {
        match self {
            ImageKind::Png => "PNG",
            ImageKind::Jpeg => "JPEG",
            ImageKind::Gif => "GIF",
            ImageKind::Webp => "WebP",
            ImageKind::Bmp => "BMP",
            ImageKind::Ico => "ICO",
            ImageKind::Svg => "SVG",
        }
    }
}

impl FileKind {
    /// The kind of the file at `path`, by extension.
    pub fn of(path: &str) -> Self {
        let extension = Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("md" | "markdown" | "mdown" | "mkd") => FileKind::Markdown,
            Some("png") => FileKind::Image(ImageKind::Png),
            Some("jpg" | "jpeg") => FileKind::Image(ImageKind::Jpeg),
            Some("gif") => FileKind::Image(ImageKind::Gif),
            Some("webp") => FileKind::Image(ImageKind::Webp),
            Some("bmp") => FileKind::Image(ImageKind::Bmp),
            Some("ico") => FileKind::Image(ImageKind::Ico),
            Some("svg") => FileKind::Image(ImageKind::Svg),
            _ => FileKind::Text,
        }
    }

    pub fn is_image(self) -> bool {
        matches!(self, FileKind::Image(_))
    }

    /// The most bytes of one version of such a file the viewer will read.
    pub fn max_bytes(self) -> u64 {
        match self {
            FileKind::Text | FileKind::Markdown => MAX_TEXT_BYTES,
            FileKind::Image(_) => MAX_IMAGE_BYTES,
        }
    }
}

/// A request for both sides of the displayed file's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentRequest {
    /// Echoed back to [`crate::DiffViewer::set_content`]; an answer to a
    /// request the viewer has moved on from is dropped.
    pub id: u64,
    /// Repository-relative path.
    pub path: String,
    /// The version the change started from, when the source has one.
    pub old: Option<FileRevision>,
    /// The version the change produced.
    pub new: FileRevision,
    /// Versions larger than this are measured but not read.
    pub max_bytes: u64,
    /// The checkout to read in, when the content belongs to one named by its
    /// source rather than to the one the tab shows: "the file on disk" is a
    /// different file in each linked worktree.
    pub checkout: Option<PathBuf>,
}

impl DiffSource {
    /// Where the two sides of this source's change live: `(old, new)`.
    ///
    /// `None` when the source names revisions the viewer cannot resolve to
    /// commits by itself — a comparison between branch names.
    pub fn content_revisions(&self) -> Option<(Option<FileRevision>, FileRevision)> {
        match self {
            DiffSource::Worktree => Some((Some(FileRevision::Index), FileRevision::Worktree)),
            DiffSource::Index => Some((Some(FileRevision::Head), FileRevision::Index)),
            DiffSource::Commit(oid) | DiffSource::Stash(oid) => {
                let oid = git2::Oid::from_str(oid).ok()?;
                Some((
                    Some(FileRevision::FirstParentOf(oid)),
                    FileRevision::Commit(oid),
                ))
            }
            DiffSource::Compare { from, to } => {
                let from = git2::Oid::from_str(from).ok()?;
                let to = git2::Oid::from_str(to).ok()?;
                Some((Some(FileRevision::Commit(from)), FileRevision::Commit(to)))
            }
            DiffSource::Checkout { base, .. } => {
                let base = git2::Oid::from_str(base).ok()?;
                Some((Some(FileRevision::Commit(base)), FileRevision::Worktree))
            }
        }
    }

    /// The checkout this source's content is read in, when it names one.
    pub fn content_checkout(&self) -> Option<&Path> {
        match self {
            DiffSource::Checkout { checkout, .. } => Some(checkout),
            DiffSource::Worktree
            | DiffSource::Index
            | DiffSource::Commit(_)
            | DiffSource::Stash(_)
            | DiffSource::Compare { .. } => None,
        }
    }
}

/// A byte count as a person reads it: `512 B`, `48.2 KB`, `3.4 MB`.
pub fn format_bytes(bytes: u64) -> SharedString {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if bytes < 1024 {
        t!("diff.size.bytes", count = bytes)
    } else if value < KIB * KIB {
        t!("diff.size.kb", size = format!("{:.1}", value / KIB))
    } else if value < KIB * KIB * KIB {
        t!("diff.size.mb", size = format!("{:.1}", value / (KIB * KIB)))
    } else {
        t!(
            "diff.size.gb",
            size = format!("{:.2}", value / (KIB * KIB * KIB))
        )
    }
}

/// Which side of a change the whole-file view shows: the result, except for a
/// deleted file, which only has what it was.
pub(crate) fn shows_old_side(kind: FileChangeKind) -> bool {
    kind == FileChangeKind::Deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_told_apart_by_extension_whatever_its_case() {
        assert_eq!(FileKind::of("README.md"), FileKind::Markdown);
        assert_eq!(FileKind::of("docs/GUIDE.MARKDOWN"), FileKind::Markdown);
        assert_eq!(
            FileKind::of("a/b/shot.PNG"),
            FileKind::Image(ImageKind::Png)
        );
        assert_eq!(FileKind::of("photo.jpeg"), FileKind::Image(ImageKind::Jpeg));
        assert_eq!(FileKind::of("icon.svg"), FileKind::Image(ImageKind::Svg));
        assert_eq!(FileKind::of("src/main.rs"), FileKind::Text);
        assert_eq!(FileKind::of("Makefile"), FileKind::Text);
        // A directory named like an image does not make its files images.
        assert_eq!(FileKind::of("assets.png/notes.txt"), FileKind::Text);
    }

    #[test]
    fn images_may_be_larger_than_text() {
        assert!(FileKind::Image(ImageKind::Png).max_bytes() > FileKind::Text.max_bytes());
        assert_eq!(FileKind::Markdown.max_bytes(), MAX_TEXT_BYTES);
    }

    #[test]
    fn each_source_names_both_sides_of_its_change() {
        assert_eq!(
            DiffSource::Worktree.content_revisions(),
            Some((Some(FileRevision::Index), FileRevision::Worktree))
        );
        assert_eq!(
            DiffSource::Index.content_revisions(),
            Some((Some(FileRevision::Head), FileRevision::Index))
        );
        let hex = "0123456789abcdef0123456789abcdef01234567";
        let oid = git2::Oid::from_str(hex).expect("oid");
        assert_eq!(
            DiffSource::Commit(hex.into()).content_revisions(),
            Some((
                Some(FileRevision::FirstParentOf(oid)),
                FileRevision::Commit(oid)
            ))
        );
        assert_eq!(
            DiffSource::Stash(hex.into()).content_revisions(),
            DiffSource::Commit(hex.into()).content_revisions()
        );
    }

    /// A checkout's uncommitted work ends at its files on disk, and those are
    /// its own: the request says which checkout to read them in.
    #[test]
    fn a_checkout_s_review_reads_its_own_working_tree() {
        let hex = "0123456789abcdef0123456789abcdef01234567";
        let oid = git2::Oid::from_str(hex).expect("oid");
        let source = DiffSource::Checkout {
            base: hex.into(),
            checkout: PathBuf::from("/work/repo-agent"),
        };
        assert_eq!(
            source.content_revisions(),
            Some((Some(FileRevision::Commit(oid)), FileRevision::Worktree))
        );
        assert_eq!(
            source.content_checkout(),
            Some(Path::new("/work/repo-agent"))
        );
        for elsewhere in [
            DiffSource::Worktree,
            DiffSource::Index,
            DiffSource::Commit(hex.into()),
            DiffSource::Compare {
                from: hex.into(),
                to: hex.into(),
            },
        ] {
            assert_eq!(elsewhere.content_checkout(), None, "{elsewhere:?}");
        }
    }

    #[test]
    fn a_comparison_of_branch_names_has_no_revisions_to_read() {
        let source = DiffSource::Compare {
            from: "main".into(),
            to: "feature".into(),
        };
        assert_eq!(source.content_revisions(), None);
        assert_eq!(
            DiffSource::Commit("not-hex".into()).content_revisions(),
            None
        );
    }

    #[test]
    fn byte_counts_step_through_units() {
        assert_eq!(format_bytes(0).as_ref(), "0 B");
        assert_eq!(format_bytes(1023).as_ref(), "1023 B");
        assert_eq!(format_bytes(1024).as_ref(), "1.0 KB");
        assert_eq!(format_bytes(49_357).as_ref(), "48.2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024 + 400_000).as_ref(), "3.4 MB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024).as_ref(), "5.00 GB");
    }

    #[test]
    fn only_a_deleted_file_is_read_from_its_old_side() {
        assert!(shows_old_side(FileChangeKind::Deleted));
        assert!(!shows_old_side(FileChangeKind::Modified));
        assert!(!shows_old_side(FileChangeKind::Added));
    }
}
