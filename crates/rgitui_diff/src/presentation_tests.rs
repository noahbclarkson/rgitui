//! View tests for the presentations beside the diff: the whole file, images,
//! and the content requests behind them.

use gpui::prelude::*;
use gpui::{div, Context, Entity, Render, Window};
use rgitui_git::{
    DiffHunk, DiffLine, FileChangeKind, FileDiff, FileRevision, FileVersion, FileVersions,
};
use rgitui_test_support::ViewTest;

use crate::image_view::{ImageSide, ImageZoom};
use crate::views::{ContentState, Presentation, RowSet};
use crate::{
    ContentRequest, ContentView, DiffDisplayMode, DiffSource, DiffViewer, DiffViewerEvent,
    NothingToActOn,
};

const PATH: &str = "src/main.rs";

/// Hosts a viewer and records what it asks the workspace for.
struct Probe {
    viewer: Entity<DiffViewer>,
    events: Vec<DiffViewerEvent>,
}

impl Probe {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        rgitui_settings::init_test(cx);
        let viewer = cx.new(DiffViewer::new);
        cx.subscribe(
            &viewer,
            |probe: &mut Self, _, event: &DiffViewerEvent, _| {
                probe.events.push(event.clone());
            },
        )
        .detach();
        viewer.update(cx, |viewer, cx| viewer.focus(window, cx));
        Self {
            viewer,
            events: Vec::new(),
        }
    }

    fn content_requests(&self) -> Vec<ContentRequest> {
        self.events
            .iter()
            .filter_map(|event| match event {
                DiffViewerEvent::ContentRequested(request) => Some(request.clone()),
                _ => None,
            })
            .collect()
    }

    fn nothing_to_act_on(&self) -> Vec<NothingToActOn> {
        self.events
            .iter()
            .filter_map(|event| match event {
                DiffViewerEvent::NothingToActOn(reason) => Some(*reason),
                _ => None,
            })
            .collect()
    }
}

impl Render for Probe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.viewer.clone())
    }
}

/// A diff whose single hunk replaces line 3 and adds line 4 of a six-line file.
fn small_diff() -> FileDiff {
    FileDiff {
        path: std::path::PathBuf::from(PATH),
        old_path: None,
        hunks: vec![DiffHunk {
            old_start: 2,
            old_lines: 3,
            new_start: 2,
            new_lines: 4,
            header: "@@ -2,3 +2,4 @@".into(),
            lines: vec![
                DiffLine::Context("two".into()),
                DiffLine::Deletion("old three".into()),
                DiffLine::Addition("three".into()),
                DiffLine::Addition("four".into()),
                DiffLine::Context("five".into()),
            ],
        }],
        additions: 2,
        deletions: 1,
        kind: FileChangeKind::Modified,
        against_first_parent: false,
    }
}

const NEW_TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";
const OLD_TEXT: &str = "one\ntwo\nold three\nfive\nsix\n";

fn loaded(text: &str) -> FileVersion {
    FileVersion::Loaded {
        bytes: text.as_bytes().to_vec(),
        binary: false,
    }
}

fn text_versions() -> FileVersions {
    FileVersions {
        old: loaded(OLD_TEXT),
        new: loaded(NEW_TEXT),
        mode_change: None,
    }
}

fn show(probe: &mut ViewTest<Probe>, diff: FileDiff, path: &str, source: DiffSource) {
    probe.update(|probe, _, cx| {
        probe.viewer.update(cx, |viewer, cx| {
            viewer.set_diff(diff, path.to_string(), source, cx);
        });
    });
}

fn viewer<R>(
    probe: &mut ViewTest<Probe>,
    f: impl FnOnce(&mut DiffViewer, &mut Context<DiffViewer>) -> R,
) -> R {
    probe.update(|probe, _, cx| probe.viewer.update(cx, f))
}

/// Answer the most recent content request with `versions`.
fn answer(probe: &mut ViewTest<Probe>, versions: FileVersions) {
    let request = probe
        .read(|probe, _| probe.content_requests().last().cloned())
        .expect("a content request");
    viewer(probe, |viewer, cx| {
        viewer.set_content(request.id, Ok(versions), cx)
    });
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([200, 100, 50, 255]));
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("encode");
    bytes
}

fn image_version(width: u32, height: u32) -> FileVersion {
    FileVersion::Loaded {
        bytes: png(width, height),
        binary: true,
    }
}

#[test]
fn a_text_diff_asks_for_no_content_until_the_whole_file_is_wanted() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    probe.read(|probe, _| assert!(probe.content_requests().is_empty()));

    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    let requests = probe.read(|probe, _| probe.content_requests());
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, PATH);
    assert_eq!(requests[0].old, Some(FileRevision::Index));
    assert_eq!(requests[0].new, FileRevision::Worktree);
    assert_eq!(requests[0].max_bytes, crate::MAX_TEXT_BYTES);
}

#[test]
fn the_whole_file_view_lists_every_line_with_the_changed_ones_marked() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());

    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.view(), ContentView::File);
        assert_eq!(viewer.row_set(), RowSet::File);
        assert_eq!(viewer.row_count(), 6);
        let changes: Vec<_> = viewer.file.rows.iter().map(|row| row.mark.change).collect();
        use crate::file_view::LineChange::*;
        assert_eq!(
            changes,
            vec![Unchanged, Unchanged, Modified, Modified, Unchanged, Unchanged]
        );
        assert_eq!(viewer.file.change_starts.as_slice(), &[2]);
        assert_eq!(viewer.file.rows[2].styled.text.as_ref(), "three");
        assert!(!viewer.content_working, "nothing is still loading");
    });
}

#[test]
fn the_hunk_keys_step_between_changes_in_the_whole_file() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());

    viewer(&mut probe, |viewer, cx| viewer.select_next_hunk(cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.highlighted_row, Some(2));
        assert_eq!(
            viewer.file_change_position().as_deref(),
            Some("Change 1 of 1")
        );
    });
}

#[test]
fn switching_views_keeps_the_cursor_on_the_same_line() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    // Rows: header, "two" (2), -old three, +three (3), +four (4), "five" (5).
    viewer(&mut probe, |viewer, cx| {
        for _ in 0..5 {
            viewer.select_next_row(cx);
        }
    });
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).highlighted_row, Some(4)));

    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());
    probe.read(|probe, cx| {
        // Diff row 4 is new-side line 4, which is file row 3.
        assert_eq!(probe.viewer.read(cx).highlighted_row, Some(3));
    });

    viewer(&mut probe, |viewer, cx| {
        viewer.select_next_row(cx);
        viewer.toggle_file_view(cx);
    });
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.view(), ContentView::Changes);
        // File row 4 is line 5, the diff's last context row.
        assert_eq!(viewer.highlighted_row, Some(5));
    });
}

#[test]
fn the_layout_key_returns_from_the_whole_file_to_the_diff() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| {
        viewer.toggle_file_view(cx);
        viewer.toggle_display_mode(cx);
    });
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.view(), ContentView::Changes);
        assert_eq!(
            viewer.display_mode,
            DiffDisplayMode::Unified,
            "the layout is unchanged"
        );
    });
}

#[test]
fn the_diff_list_is_resized_when_the_whole_file_gives_way_to_another_layout() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| {
        assert_eq!(
            viewer.wrap_list_state.item_count(),
            viewer.display_rows.len()
        );
        viewer.toggle_file_view(cx);
        viewer.show_changes(DiffDisplayMode::SideBySide, cx);
    });
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.row_set(), RowSet::Split);
        assert_ne!(
            viewer.sbs_rows.len(),
            viewer.display_rows.len(),
            "the fixture pairs a deletion with an addition"
        );
        assert_eq!(
            viewer.wrap_list_state.item_count(),
            viewer.sbs_rows.len(),
            "a list longer than its rows indexes past their end"
        );
    });
}

#[test]
fn hunk_operations_in_the_whole_file_view_explain_themselves() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());

    viewer(&mut probe, |viewer, cx| {
        viewer.select_next_hunk(cx);
        viewer.stage_selection(cx);
        viewer.stage_current_hunk(cx);
        viewer.toggle_partial_mode(cx);
    });
    probe.read(|probe, cx| {
        assert_eq!(
            probe.nothing_to_act_on(),
            vec![NothingToActOn::NotInDiff; 3]
        );
        assert!(!probe
            .events
            .iter()
            .any(|event| matches!(event, DiffViewerEvent::PartialChangeRequested(_))));
        assert!(!probe.viewer.read(cx).partial_mode);
    });
}

#[test]
fn the_view_chosen_stays_for_the_next_file() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());

    show(
        &mut probe,
        small_diff(),
        "src/other.rs",
        DiffSource::Worktree,
    );
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.view(), ContentView::File);
        assert!(
            viewer.file.rows.is_empty(),
            "the previous file's rows are gone"
        );
        assert_eq!(probe.content_requests().len(), 2);
        assert_eq!(probe.content_requests()[1].path, "src/other.rs");
    });
}

#[test]
fn a_revealed_line_shows_the_whole_file_for_that_file_only() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.reveal_file_line(6, cx));
    answer(&mut probe, text_versions());
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.view(), ContentView::File);
        assert_eq!(viewer.highlighted_row, Some(5), "line 6 has the cursor");
    });

    show(
        &mut probe,
        small_diff(),
        "src/other.rs",
        DiffSource::Worktree,
    );
    probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).view(), ContentView::Changes);
    });
}

#[test]
fn a_line_past_the_end_lands_on_the_last_line() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.reveal_file_line(900, cx));
    answer(&mut probe, text_versions());
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).highlighted_row, Some(5)));
}

#[test]
fn an_answer_to_a_request_the_viewer_moved_on_from_is_dropped() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    let stale = probe.read(|probe, _| probe.content_requests()[0].clone());

    show(
        &mut probe,
        small_diff(),
        "src/other.rs",
        DiffSource::Worktree,
    );
    viewer(&mut probe, |viewer, cx| {
        viewer.set_content(stale.id, Ok(text_versions()), cx)
    });
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert!(matches!(viewer.content, ContentState::Unloaded));
        assert!(viewer.file.rows.is_empty());
    });
}

#[test]
fn a_refresh_keeps_the_rows_on_screen_until_the_new_content_arrives() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(&mut probe, text_versions());

    let mut changed = small_diff();
    changed.hunks[0]
        .lines
        .push(DiffLine::Addition("seven".into()));
    changed.additions += 1;
    show(&mut probe, changed, PATH, DiffSource::Worktree);
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.row_count(), 6, "the old rows are still shown");
        assert_eq!(
            probe.content_requests().len(),
            2,
            "and new content was asked for"
        );
    });

    answer(
        &mut probe,
        FileVersions {
            old: loaded(OLD_TEXT),
            new: loaded("one\ntwo\nthree\nfour\nfive\nsix\nseven\n"),
            mode_change: None,
        },
    );
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).row_count(), 7));
}

#[test]
fn a_deleted_file_is_read_from_the_side_that_had_it() {
    let mut probe = ViewTest::open(Probe::new);
    let mut diff = small_diff();
    diff.kind = FileChangeKind::Deleted;
    show(&mut probe, diff, PATH, DiffSource::Index);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(
        &mut probe,
        FileVersions {
            old: loaded(OLD_TEXT),
            new: FileVersion::Missing,
            mode_change: None,
        },
    );
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert!(viewer.file_shows_old_side);
        assert_eq!(viewer.row_count(), 5);
        assert!(viewer
            .file
            .rows
            .iter()
            .all(|row| row.mark.change == crate::file_view::LineChange::Removed));
    });
}

#[test]
fn a_file_with_no_text_says_why_instead_of_listing_rows() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    answer(
        &mut probe,
        FileVersions {
            old: FileVersion::Missing,
            new: FileVersion::TooLarge { size: 9_000_000 },
            mode_change: None,
        },
    );
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.row_count(), 0);
        assert_eq!(
            viewer.file_issue,
            Some(crate::views::TextIssue::TooLarge { size: 9_000_000 })
        );
        assert!(!viewer.content_working);
    });
}

#[test]
fn a_failed_read_is_kept_as_the_reason() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    let request = probe.read(|probe, _| probe.content_requests()[0].clone());
    viewer(&mut probe, |viewer, cx| {
        viewer.set_content(request.id, Err("object not found".into()), cx)
    });
    probe.read(|probe, cx| {
        assert!(matches!(
            &probe.viewer.read(cx).content,
            ContentState::Failed(message) if message.as_ref() == "object not found"
        ));
    });
}

#[test]
fn an_image_is_shown_as_a_picture_and_asks_for_its_bytes_at_once() {
    let mut probe = ViewTest::open(Probe::new);
    let mut diff = small_diff();
    diff.hunks.clear();
    show(
        &mut probe,
        diff,
        "docs/shot.png",
        DiffSource::Commit("0123456789abcdef0123456789abcdef01234567".into()),
    );
    let requests = probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).presentation(), Presentation::Image);
        probe.content_requests()
    });
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].max_bytes, crate::MAX_IMAGE_BYTES);
    assert!(matches!(
        requests[0].old,
        Some(FileRevision::FirstParentOf(_))
    ));

    answer(
        &mut probe,
        FileVersions {
            old: image_version(4, 2),
            new: image_version(8, 6),
            mode_change: None,
        },
    );
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        let size = |side: &ImageSide| match side {
            ImageSide::Ready(image) => Some((image.width, image.height)),
            _ => None,
        };
        assert_eq!(size(&viewer.images.old), Some((4, 2)));
        assert_eq!(size(&viewer.images.new), Some((8, 6)));
        assert!(!viewer.content_working);
    });
}

#[test]
fn moving_to_another_file_releases_the_decoded_images() {
    let mut probe = ViewTest::open(Probe::new);
    let mut diff = small_diff();
    diff.hunks.clear();
    show(&mut probe, diff, "docs/shot.png", DiffSource::Worktree);
    answer(
        &mut probe,
        FileVersions {
            old: FileVersion::Missing,
            new: image_version(8, 6),
            mode_change: None,
        },
    );
    let render = probe.read(|probe, cx| match &probe.viewer.read(cx).images.new {
        ImageSide::Ready(image) => std::sync::Arc::downgrade(&image.render),
        _ => panic!("the image should be decoded"),
    });
    assert!(render.upgrade().is_some());

    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert!(matches!(viewer.images.new, ImageSide::Missing));
    });
    assert!(render.upgrade().is_none(), "nothing still holds the bitmap");
}

#[test]
fn the_zoom_key_only_acts_on_an_image() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_image_zoom(cx));
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).image_zoom, ImageZoom::Fit));

    let mut diff = small_diff();
    diff.hunks.clear();
    show(&mut probe, diff, "a.png", DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_image_zoom(cx));
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).image_zoom, ImageZoom::Actual));
}

#[test]
fn an_svg_is_a_picture_until_its_source_is_asked_for() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), "icon.svg", DiffSource::Worktree);
    probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).presentation(), Presentation::Image);
    });
    viewer(&mut probe, |viewer, cx| viewer.toggle_rendered(cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.presentation(), Presentation::Changes);
        assert_eq!(viewer.row_set(), RowSet::Unified);
    });
}

#[test]
fn asking_for_a_rendered_view_of_plain_text_says_there_is_none() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_rendered(cx));
    probe.read(|probe, _| {
        assert_eq!(
            probe.nothing_to_act_on(),
            vec![NothingToActOn::NotRenderable]
        );
    });
}

const OLD_GUIDE: &str = "# Guide\n\nFirst paragraph.\n\nGoing away.\n\n![logo](img/logo.png)\n";
const NEW_GUIDE: &str =
    "# Guide\n\nFirst paragraph, reworded.\n\n![logo](img/logo.png)\n\nA new ending.\n";
const GUIDE_PATH: &str = "docs/GUIDE.md";

/// Show the guide's change rendered, with its content answered.
fn show_rendered_guide(probe: &mut ViewTest<Probe>) {
    show(probe, small_diff(), GUIDE_PATH, DiffSource::Worktree);
    viewer(probe, |viewer, cx| viewer.toggle_rendered(cx));
    answer(
        probe,
        FileVersions {
            old: loaded(OLD_GUIDE),
            new: loaded(NEW_GUIDE),
            mode_change: None,
        },
    );
}

#[test]
fn markdown_is_source_until_its_rendered_view_is_asked_for() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), GUIDE_PATH, DiffSource::Worktree);
    probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).presentation(), Presentation::Changes);
        assert!(probe.content_requests().is_empty());
    });

    viewer(&mut probe, |viewer, cx| viewer.toggle_rendered(cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.presentation(), Presentation::Markdown);
        assert!(viewer.is_rendered());
        assert_eq!(probe.content_requests().len(), 1);
    });
}

#[test]
fn the_rendered_diff_pairs_blocks_and_the_preview_shows_the_new_document() {
    let mut probe = ViewTest::open(Probe::new);
    show_rendered_guide(&mut probe);
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        use crate::prose::RowChange::*;
        let changes: Vec<_> = viewer.prose.rows.iter().map(|row| row.change()).collect();
        assert_eq!(
            changes,
            vec![Unchanged, Modified, Removed, Unchanged, Added]
        );
        assert_eq!(viewer.row_count(), 5);
        assert_eq!(viewer.prose_change_position().as_deref(), Some("2 changes"));
    });

    viewer(&mut probe, |viewer, cx| viewer.toggle_file_view(cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.presentation(), Presentation::Markdown);
        assert_eq!(
            viewer.row_count(),
            4,
            "the removed block is not part of the document"
        );
        assert_eq!(
            probe
                .content_requests()
                .iter()
                .filter(|request| request.path == GUIDE_PATH)
                .count(),
            1,
            "switching layout reuses the content already read"
        );
    });
}

#[test]
fn the_hunk_keys_step_between_changed_blocks() {
    let mut probe = ViewTest::open(Probe::new);
    show_rendered_guide(&mut probe);
    viewer(&mut probe, |viewer, cx| viewer.select_next_hunk(cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.highlighted_row, Some(1));
        assert_eq!(
            viewer.prose_change_position().as_deref(),
            Some("Change 1 of 2")
        );
    });
    viewer(&mut probe, |viewer, cx| viewer.select_next_hunk(cx));
    probe.read(|probe, cx| assert_eq!(probe.viewer.read(cx).highlighted_row, Some(4)));
}

#[test]
fn images_a_document_embeds_are_loaded_from_the_repository_and_released_with_it() {
    let mut probe = ViewTest::open(Probe::new);
    show_rendered_guide(&mut probe);
    let request = probe.read(|probe, _| {
        let requests = probe.content_requests();
        assert_eq!(requests.len(), 2);
        requests[1].clone()
    });
    assert_eq!(request.path, "docs/img/logo.png");
    assert_eq!(request.old, None);
    assert_eq!(request.new, FileRevision::Worktree);
    assert_eq!(request.max_bytes, crate::MAX_EMBEDDED_IMAGE_BYTES);

    viewer(&mut probe, |viewer, cx| {
        viewer.set_content(
            request.id,
            Ok(FileVersions {
                old: FileVersion::Missing,
                new: image_version(4, 4),
                mode_change: None,
            }),
            cx,
        )
    });
    let render = probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        std::sync::Arc::downgrade(
            viewer
                .prose_images
                .get("img/logo.png")
                .expect("the image is keyed by its destination as written"),
        )
    });

    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert!(viewer.prose_images.is_empty());
        assert!(viewer.prose.rows.is_empty());
    });
    assert!(render.upgrade().is_none(), "nothing still holds the bitmap");
}

#[test]
fn a_document_too_large_to_render_says_so() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), GUIDE_PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_rendered(cx));
    let huge = "word ".repeat(crate::MAX_MARKDOWN_BYTES as usize / 4);
    answer(
        &mut probe,
        FileVersions {
            old: loaded(OLD_GUIDE),
            new: loaded(&huge),
            mode_change: None,
        },
    );
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert!(matches!(
            viewer.prose_issue,
            Some(crate::views::TextIssue::TooLarge { .. })
        ));
        assert_eq!(viewer.row_count(), 0);
    });
}

#[test]
fn a_search_result_in_a_markdown_file_shows_its_source() {
    let mut probe = ViewTest::open(Probe::new);
    show_rendered_guide(&mut probe);
    show(&mut probe, small_diff(), GUIDE_PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.reveal_file_line(3, cx));
    probe.read(|probe, cx| {
        let viewer = probe.viewer.read(cx);
        assert_eq!(viewer.presentation(), Presentation::File);
        assert!(!viewer.is_rendered());
    });
}

#[test]
fn a_change_with_no_lines_asks_what_the_file_is() {
    let mut probe = ViewTest::open(Probe::new);
    let mut diff = small_diff();
    diff.hunks.clear();
    show(&mut probe, diff, "data.bin", DiffSource::Worktree);
    probe.read(|probe, _| assert_eq!(probe.content_requests().len(), 1));
}

#[test]
fn the_layout_survives_selecting_another_file() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    viewer(&mut probe, |viewer, cx| viewer.toggle_display_mode(cx));
    viewer(&mut probe, |viewer, cx| {
        viewer.set_diff_loading("src/other.rs".into(), DiffSource::Worktree, cx);
        viewer.set_diff(
            small_diff(),
            "src/other.rs".into(),
            DiffSource::Worktree,
            cx,
        );
    });
    probe.read(|probe, cx| {
        assert_eq!(
            probe.viewer.read(cx).display_mode,
            DiffDisplayMode::SideBySide,
            "selecting another file used to reset the layout to unified"
        );
    });
}

#[test]
fn the_layout_follows_the_diff_view_mode_setting() {
    let set_mode = |probe: &mut ViewTest<Probe>, mode| {
        probe.update(|_, _, cx| {
            cx.update_global::<rgitui_settings::SettingsState, _>(|state, _| {
                state.settings_mut().diff.view_mode = mode;
            });
        });
    };
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).display_mode, DiffDisplayMode::Unified);
    });

    set_mode(&mut probe, rgitui_settings::DiffViewMode::SideBySide);
    probe.read(|probe, cx| {
        assert_eq!(
            probe.viewer.read(cx).display_mode,
            DiffDisplayMode::SideBySide
        );
    });

    // A layout picked in the viewer stands until the setting itself changes.
    viewer(&mut probe, |viewer, cx| viewer.toggle_display_mode(cx));
    set_mode(&mut probe, rgitui_settings::DiffViewMode::SideBySide);
    probe.read(|probe, cx| {
        assert_eq!(probe.viewer.read(cx).display_mode, DiffDisplayMode::Unified);
    });
}

#[test]
fn a_diff_row_is_shaped_in_the_code_font_not_the_interface_font() {
    let mut probe = ViewTest::open(Probe::new);
    show(&mut probe, small_diff(), PATH, DiffSource::Worktree);
    probe.update(|probe, window, cx| {
        probe.viewer.update(cx, |viewer, cx| {
            let painter = viewer.row_painter(window, cx);
            let interface = window.text_style().font_family;
            assert_ne!(
                interface, painter.code_font.family,
                "the window's own font is not the code font"
            );
            let mut shaped = 0;
            for row in viewer.display_rows.iter() {
                let crate::DisplayRow::Line { styled, .. } = row else {
                    continue;
                };
                for run in painter.code_runs(styled, &viewer.palette, gpui::black(), window) {
                    assert_eq!(run.font.family, painter.code_font.family);
                    assert_eq!(run.font.features, painter.code_font.features);
                    shaped += 1;
                }
            }
            assert!(shaped > 0, "the rows have runs to check");
        });
    });
}
