//! The selection rendered Markdown bodies share, and the element they sit in.
//!
//! The selecting itself is [`rgitui_ui::selectable_text`]; this adds what a
//! Markdown host needs from the workspace: the key context and the copy,
//! select-all and Escape actions, which `rgitui_ui` cannot name.

use gpui::prelude::*;
use gpui::{div, App, Div, ElementId, FocusHandle, Stateful};
use rgitui_ui::selectable_text::DocumentText;
use rgitui_ui::TextSelection;

use crate::keymap::actions;

/// A selection shared by every Markdown body rendered with it, plus the focus
/// handle that receives copy and select-all while one of them was clicked last.
#[derive(Clone)]
pub struct MarkdownSelection {
    selection: TextSelection,
}

impl MarkdownSelection {
    pub fn new(cx: &mut App) -> Self {
        Self {
            selection: TextSelection::new(cx.focus_handle()),
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        self.selection.focus_handle()
    }

    /// The selection the bodies' runs draw and extend.
    pub(crate) fn text_selection(&self) -> &TextSelection {
        &self.selection
    }

    /// Whether any text is selected.
    pub fn has_selection(&self) -> bool {
        self.selection.has_selection()
    }

    /// The selected text as it reads, with paragraphs separated by a blank
    /// line, list items and table rows by a new line and cells by a tab.
    pub fn selected_text(&self) -> Option<String> {
        self.selection.selected_text()
    }

    pub fn clear(&self) {
        self.selection.clear();
    }

    /// Selects everything under this handle, including text a scrolling host
    /// has not drawn yet.
    pub fn select_all(&self) {
        self.selection.select_all();
    }

    /// Copies the selection; returns whether there was anything to copy.
    pub fn copy(&self, cx: &mut App) -> bool {
        self.selection.copy(cx)
    }

    pub(crate) fn scope(&self, scope: u64) -> SelectionScope {
        SelectionScope {
            selection: self.clone(),
            scope,
        }
    }

    pub(crate) fn notify(&self, cx: &mut App) {
        self.selection.notify(cx);
    }

    /// The element every Markdown body using this selection should sit in.
    ///
    /// It takes keyboard focus when text inside it is clicked, so
    /// `secondary-c` copies and `secondary-a` selects all of it, and Escape
    /// clears a selection before it closes anything. It also follows a drag
    /// that leaves the text it started in, and clears the selection when a
    /// press inside it lands on no text.
    pub fn container(&self, id: impl Into<ElementId>) -> Stateful<Div> {
        self.selection.set_document_text(None);
        self.container_element(id)
    }

    /// [`Self::container`] for a host that draws only the part of its
    /// document on screen. `document_text` is what Select All then copies.
    pub fn container_for_document(
        &self,
        id: impl Into<ElementId>,
        document_text: DocumentText,
    ) -> Stateful<Div> {
        self.selection.set_document_text(Some(document_text));
        self.container_element(id)
    }

    fn container_element(&self, id: impl Into<ElementId>) -> Stateful<Div> {
        let copy = self.clone();
        let select_all = self.clone();
        let cancel = self.clone();
        div()
            .id(id)
            .key_context("MarkdownText")
            .track_focus(self.focus_handle())
            .relative()
            .on_action(move |_: &actions::CopyText, _window, cx| {
                if !copy.copy(cx) {
                    cx.propagate();
                }
            })
            .on_action(move |_: &actions::SelectAllText, _window, cx| {
                select_all.select_all();
                select_all.notify(cx);
            })
            .on_action(move |_: &actions::Cancel, _window, cx| {
                if cancel.has_selection() {
                    cancel.clear();
                    cancel.notify(cx);
                } else {
                    cx.propagate();
                }
            })
            .child(self.selection.tracker())
    }
}

/// A selection handle and the body (`scope`) a render call belongs to.
#[derive(Clone)]
pub struct SelectionScope {
    pub(crate) selection: MarkdownSelection,
    pub(crate) scope: u64,
}
