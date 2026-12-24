//! The diff viewer's Markdown preview, rendered with the workspace's
//! Markdown renderer.
//!
//! `rgitui_diff` sits below this crate and cannot name the renderer, so the
//! viewer asks for its blocks through [`rgitui_diff::MarkdownRenderer`] and
//! this is the implementation every tab's viewer is given. The viewer decides
//! what the blocks are, which changed and where each goes; this only turns one
//! block's source into an element, at reading size, with the text selectable.

use gpui::{AnyElement, App, Div, ElementId, Stateful};
use rgitui_diff::{DocumentText, MarkdownBlock, MarkdownRenderer};

use crate::markdown_view::{
    render_markdown_with, MarkdownOptions, MarkdownScale, MarkdownSelection, RemoteImages,
};

/// Renders preview blocks, and holds the text selection that can run across
/// them.
pub(crate) struct PreviewRenderer {
    selection: MarkdownSelection,
}

impl PreviewRenderer {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            selection: MarkdownSelection::new(cx),
        }
    }
}

impl MarkdownRenderer for PreviewRenderer {
    fn render_block(&self, block: MarkdownBlock<'_>, cx: &App) -> AnyElement {
        let images = block.images;
        let options = MarkdownOptions {
            scale: MarkdownScale::Document,
            // Only what the viewer has loaded from the repository: a preview
            // of a file does not reach out to the network.
            image_resolver: Some(std::rc::Rc::new(move |destination: &str| {
                images(destination)
            })),
            remote_images: RemoteImages::Never,
            selection: Some(self.selection.scope(block.scope)),
            ..MarkdownOptions::default()
        };
        render_markdown_with(block.source, &options, cx)
    }

    fn container(&self, id: ElementId, document_text: DocumentText) -> Stateful<Div> {
        self.selection.container_for_document(id, document_text)
    }

    fn copy_selection(&self, cx: &mut App) -> bool {
        self.selection.copy(cx)
    }

    fn select_all(&self) {
        self.selection.select_all();
    }

    fn clear_selection(&self) {
        self.selection.clear();
    }
}
