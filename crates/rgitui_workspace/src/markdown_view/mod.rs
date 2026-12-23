//! Rendered Markdown: commit bodies, pull-request and issue descriptions and
//! comments, and (through `render_markdown_with`) full documents.
//!
//! * [`parse`] turns source into a small block tree, cached per source text.
//! * [`commit`] does the same for a commit message, keeping what it says.
//! * [`render`] lays the tree out with explicit colours and a type scale.
//! * [`markdown_selection`] makes the rendered text selectable and copyable.

mod commit;
mod markdown_selection;
mod parse;
mod render;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{div, AnyElement, App, ElementId};

use parse::Document;
use render::Renderer;

pub use markdown_selection::{MarkdownSelection, SelectionScope};
pub use render::{GithubRepoRef, ImageResolver, MarkdownFlavor, MarkdownOptions, MarkdownScale};

const MARKDOWN_CACHE_MAX_ENTRIES: usize = 128;
const MARKDOWN_CACHE_MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;

/// Parsed documents keyed by their source, so a body is parsed once however
/// often the view showing it renders. One per flavour.
#[derive(Default)]
struct MarkdownCache {
    flavor: MarkdownFlavor,
    entries: HashMap<String, Arc<Document>>,
    recency: VecDeque<String>,
    source_bytes: usize,
}

impl MarkdownCache {
    fn get_or_parse(&mut self, text: &str) -> Arc<Document> {
        if let Some(document) = self.entries.get(text).cloned() {
            self.touch(text);
            return document;
        }

        let document = Arc::new(match self.flavor {
            MarkdownFlavor::Document => parse::parse(text),
            MarkdownFlavor::Comment => parse::parse_comment(text),
            MarkdownFlavor::CommitMessage => commit::parse(text),
        });
        if text.len() > MARKDOWN_CACHE_MAX_SOURCE_BYTES {
            return document;
        }
        while self.entries.len() >= MARKDOWN_CACHE_MAX_ENTRIES
            || self.source_bytes.saturating_add(text.len()) > MARKDOWN_CACHE_MAX_SOURCE_BYTES
        {
            let Some(oldest) = self.recency.pop_front() else {
                break;
            };
            if self.entries.remove(&oldest).is_some() {
                self.source_bytes = self.source_bytes.saturating_sub(oldest.len());
            }
        }
        self.source_bytes += text.len();
        self.recency.push_back(text.to_owned());
        self.entries.insert(text.to_owned(), Arc::clone(&document));
        document
    }

    fn touch(&mut self, text: &str) {
        if self.recency.back().is_some_and(|last| last == text) {
            return;
        }
        self.recency.retain(|existing| existing != text);
        self.recency.push_back(text.to_owned());
    }
}

thread_local! {
    static MARKDOWN_CACHES: RefCell<HashMap<MarkdownFlavor, MarkdownCache>> =
        RefCell::new(HashMap::new());
}

fn cached_document(text: &str, flavor: MarkdownFlavor) -> Arc<Document> {
    MARKDOWN_CACHES.with(|caches| {
        caches
            .borrow_mut()
            .entry(flavor)
            .or_insert_with(|| MarkdownCache {
                flavor,
                ..MarkdownCache::default()
            })
            .get_or_parse(text)
    })
}

/// Render `text` as Markdown at the compact (side panel) scale, not
/// selectable. Colours come from the theme, so the result reads the same on
/// any surface.
pub fn render_markdown(text: &str, cx: &App) -> AnyElement {
    render_markdown_with(text, &MarkdownOptions::default(), cx)
}

/// Render `text` as Markdown with the given options. A single block renders
/// with no margin of its own, so callers that lay blocks out themselves own
/// the space between them.
/// Whether remote images in GitHub markdown are allowed by `settings`.
/// Pure so the default-off contract can be tested without a running app.
pub fn remote_images_enabled(settings: &rgitui_settings::AppSettings) -> bool {
    settings.fetch_remote_images
}

/// Whether the running app's settings allow remote markdown images. Off when
/// no settings global has been installed yet.
pub fn remote_images_enabled_in(cx: &App) -> bool {
    cx.try_global::<rgitui_settings::SettingsState>()
        .is_some_and(|state| remote_images_enabled(state.settings()))
}

pub fn render_markdown_with(text: &str, options: &MarkdownOptions, cx: &App) -> AnyElement {
    if text.trim().is_empty() {
        return div().into_any_element();
    }
    let document = cached_document(text, options.flavor);
    if document.blocks.is_empty() {
        return div().into_any_element();
    }
    let id = match &options.selection {
        Some(scope) => scope.scope,
        None => {
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            hasher.finish()
        }
    };
    Renderer::new(options, cx).render(&document, ElementId::NamedInteger("markdown".into(), id))
}

/// `text` as one run of plain text — a commit subject, an issue title — not
/// interpreted as Markdown, but selectable and with its URLs linked like a
/// body's. Size and weight come from where it is placed.
pub fn render_plain_text(text: &str, options: &MarkdownOptions, cx: &App) -> AnyElement {
    Renderer::new(options, cx).plain(text)
}

/// `text` with the Markdown stripped: what the rendered body reads as, one
/// paragraph, list item or table row per line.
pub fn markdown_plain_text(text: &str) -> String {
    parse::plain_text(&cached_document(text, MarkdownFlavor::Document))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_markdown_images_are_off_by_default_and_opt_in() {
        let settings = rgitui_settings::AppSettings::default();
        assert!(!remote_images_enabled(&settings));
        assert!(!MarkdownOptions::default().load_remote_images);
        let mut enabled = settings;
        enabled.fetch_remote_images = true;
        assert!(remote_images_enabled(&enabled));
    }

    #[test]
    fn repository_markdown_preview_stays_local_only() {
        const SOURCE: &str = include_str!("../markdown_preview.rs");
        assert!(SOURCE.contains("load_remote_images: false"));
        assert!(!SOURCE.contains("load_remote_images: true"));
        assert!(!SOURCE.contains("remote_images_enabled"));
    }

    #[test]
    fn github_panels_follow_the_remote_image_setting() {
        for source in [
            include_str!("../prs_panel.rs"),
            include_str!("../issues_panel.rs"),
            include_str!("../github_view.rs"),
        ] {
            assert!(source.contains("remote_images_enabled_in(cx)"));
            assert!(!source.contains("load_remote_images: true"));
        }
    }

    #[test]
    fn markdown_cache_reuses_parsed_documents() {
        let mut cache = MarkdownCache::default();
        let first = cache.get_or_parse("**cached** body");
        let second = cache.get_or_parse("**cached** body");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn markdown_cache_is_bounded_by_entry_count() {
        let mut cache = MarkdownCache::default();
        for index in 0..=MARKDOWN_CACHE_MAX_ENTRIES {
            cache.get_or_parse(&format!("body {index}"));
        }
        assert_eq!(cache.entries.len(), MARKDOWN_CACHE_MAX_ENTRIES);
        assert!(!cache.entries.contains_key("body 0"));
    }

    #[test]
    fn the_same_text_reads_differently_by_flavour() {
        let shown = |flavor| parse::plain_text(&cached_document("a <T>\nb", flavor));
        assert_eq!(shown(MarkdownFlavor::Document), "a  b");
        assert_eq!(shown(MarkdownFlavor::Comment), "a \nb");
        assert_eq!(shown(MarkdownFlavor::CommitMessage), "a <T>\nb");
    }

    #[test]
    fn plain_text_strips_markup() {
        assert_eq!(
            markdown_plain_text("## Title\n\n- **one** `two`\n- [three](https://x.test)"),
            "Title\none two\nthree"
        );
    }
}

#[cfg(test)]
mod view_tests {
    use gpui::{
        div, point, px, Context, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
        MouseUpEvent, Render, Window,
    };
    use rgitui_test_support::ViewTest;

    use super::*;

    const BODY: &str = "First paragraph.\n\n- item one\n- item two\n\nLast paragraph.";

    /// Two bodies under one selection, the way the pull-request panel shows a
    /// description and a comment, inside the `Workspace` context the shipped
    /// bindings need.
    struct Host {
        selection: MarkdownSelection,
    }

    impl Host {
        fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
            Self {
                selection: MarkdownSelection::new(cx),
            }
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = MarkdownOptions {
                selection: Some(self.selection.scope(0)),
                ..MarkdownOptions::default()
            };
            let comment = MarkdownOptions {
                selection: Some(self.selection.scope(1)),
                ..MarkdownOptions::default()
            };
            div().key_context("Workspace").size_full().child(
                self.selection
                    .container("text")
                    .w(px(400.))
                    .child(render_markdown_with(BODY, &body, cx))
                    .child(render_markdown_with("A comment.", &comment, cx)),
            )
        }
    }

    fn drag(
        host: &mut ViewTest<Host>,
        from: gpui::Point<gpui::Pixels>,
        to: gpui::Point<gpui::Pixels>,
    ) {
        host.simulate_event(MouseDownEvent {
            position: from,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        host.simulate_event(MouseMoveEvent {
            position: to,
            modifiers: Modifiers::default(),
            pressed_button: Some(MouseButton::Left),
        });
        host.simulate_event(MouseUpEvent {
            position: to,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
    }

    fn clipboard(host: &ViewTest<Host>) -> Option<String> {
        host.read(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    #[test]
    fn dragging_from_the_first_word_past_the_end_selects_every_body() {
        let mut host = ViewTest::open(Host::new);
        host.draw();

        drag(&mut host, point(px(1.), px(2.)), point(px(399.), px(2000.)));

        let selected = host.read(|host, _| host.selection.selected_text());
        assert_eq!(
            selected.as_deref(),
            Some("First paragraph.\n\nitem one\nitem two\n\nLast paragraph.\n\nA comment.")
        );
    }

    #[test]
    fn copy_puts_the_selection_on_the_clipboard() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        drag(&mut host, point(px(1.), px(2.)), point(px(399.), px(2000.)));

        host.simulate_keystroke("secondary-c");

        assert_eq!(
            clipboard(&host).as_deref(),
            Some("First paragraph.\n\nitem one\nitem two\n\nLast paragraph.\n\nA comment.")
        );
    }

    #[test]
    fn select_all_takes_every_body_after_a_click_in_the_text() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_click(point(px(1.), px(2.)), MouseButton::Left);
        assert!(!host.read(|host, _| host.selection.has_selection()));

        host.simulate_keystroke("secondary-a");
        host.simulate_keystroke("secondary-c");

        assert_eq!(
            clipboard(&host).as_deref(),
            Some("First paragraph.\n\nitem one\nitem two\n\nLast paragraph.\n\nA comment.")
        );
    }

    #[test]
    fn escape_clears_a_selection() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_click(point(px(1.), px(2.)), MouseButton::Left);
        host.simulate_keystroke("secondary-a");
        assert!(host.read(|host, _| host.selection.has_selection()));

        host.simulate_keystroke("escape");

        assert!(!host.read(|host, _| host.selection.has_selection()));
    }

    #[test]
    fn double_click_selects_a_word() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.simulate_event(MouseDownEvent {
            position: point(px(2.), px(2.)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        host.simulate_event(MouseUpEvent {
            position: point(px(2.), px(2.)),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
        });
        assert_eq!(
            host.read(|host, _| host.selection.selected_text())
                .as_deref(),
            Some("First")
        );
    }
}
