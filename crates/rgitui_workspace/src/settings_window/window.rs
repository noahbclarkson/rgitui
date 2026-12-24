use gpui::prelude::*;
use gpui::{
    div, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Pixels, Render, Subscription, Window,
};
use rgitui_settings::{SavedWindowBounds, SettingsState};
use rgitui_theme::{ActiveTheme, StyledExt, ThemeState};

use super::events::SettingsViewEvent;
use super::view::SettingsView;

/// Top-level entity rendered into a dedicated OS window that hosts the
/// shared `SettingsView`. Keeps the inner view focused, repaints on global
/// theme/settings changes, and handles Esc — independent of the main
/// workspace window.
pub struct SettingsWindow {
    view: Entity<SettingsView>,
    focus: FocusHandle,
    last_saved_bounds: Option<Bounds<Pixels>>,
    /// The same UI font the main window draws in; this window is its own
    /// root, so it inherits nothing from the workspace.
    ui_font: crate::ui_font::UiFontCache,
    _theme_observer: Subscription,
    _settings_observer: Subscription,
    _view_subscription: Subscription,
}

use crate::keymap;
use crate::{CommandId, Workspace};

impl SettingsWindow {
    /// Construct a `SettingsWindow`. Must be called inside the new window's
    /// `cx.open_window` callback so the inner `SettingsView` (and its
    /// `TextInput` children) bind to the new window's focus tree.
    ///
    /// Takes focus straight away: with nothing focused, gpui matches keystrokes
    /// against the window root alone, which is outside the `SettingsWindow` key
    /// context, so Esc and Quit would do nothing until the user clicked.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = cx.new(SettingsView::new);
        view.update(cx, |v, cx| v.reload_from_settings(cx));

        let theme_observer = cx.observe_global::<ThemeState>(|_, cx| cx.notify());
        let settings_observer = cx.observe_global::<SettingsState>(|_, cx| cx.notify());

        let view_subscription =
            cx.subscribe(&view, |_this, _view, _event: &SettingsViewEvent, cx| {
                cx.notify();
            });

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // The caption's close button and the system's own close do not go
        // through `close`, and a field still focused has not committed.
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| this.commit_pending_edits(cx))
                .ok();
            true
        });

        Self {
            view,
            focus,
            last_saved_bounds: None,
            ui_font: Default::default(),
            _theme_observer: theme_observer,
            _settings_observer: settings_observer,
            _view_subscription: view_subscription,
        }
    }

    /// Update the in-memory bounds in `SettingsState` if they changed since the
    /// last render. The on-disk write is deferred to window close so drag-resize
    /// doesn't trigger a `state.save()` per frame.
    fn persist_bounds_if_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        let current = window.bounds();
        if self
            .last_saved_bounds
            .map(|prev| prev == current)
            .unwrap_or(false)
        {
            return;
        }

        let saved = SavedWindowBounds {
            x: current.origin.x.into(),
            y: current.origin.y.into(),
            width: current.size.width.into(),
            height: current.size.height.into(),
        };

        let initial = self.last_saved_bounds.is_none();
        self.last_saved_bounds = Some(current);

        if initial {
            return;
        }

        if !cx.has_global::<SettingsState>() {
            return;
        }

        cx.update_global::<SettingsState, _>(|state, _| {
            state.set_settings_window_bounds(Some(saved));
        });
    }

    /// Handle to the inner `SettingsView` entity. Useful for plumbing events
    /// across windows in later phases.
    pub fn view(&self) -> &Entity<SettingsView> {
        &self.view
    }

    /// Runs a keyboard command scoped to `SettingsWindow`.
    ///
    /// Each window owns its own dismissal: workspace overlays are not visible
    /// from here and cannot be dismissed from here.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            // Esc closes an open model list or dropdown first, and the window
            // only once nothing inside the page is open.
            CommandId::Cancel => {
                let dismissed = self
                    .view
                    .update(cx, |view, cx| view.dismiss_open_overlay(cx));
                if !dismissed {
                    self.close(window, cx);
                }
            }
            _ => cx.propagate(),
        }
    }

    /// Close the window, flushing any text field whose edit has not yet been
    /// committed.
    ///
    /// Controls autosave on change and text inputs flush on Enter and on blur,
    /// so this is a safety net rather than the primary path — but closing a
    /// window is not a way to discard a pasted secret.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_edits(cx);
        window.remove_window();
    }

    /// Saves any text field edit not yet committed. Quitting closes this window
    /// without going through [`Self::close`], so it calls this first.
    pub(crate) fn commit_pending_edits(&mut self, cx: &mut Context<Self>) {
        self.view
            .update(cx, |view, cx| view.commit_pending_edits(cx));
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.persist_bounds_if_changed(window, cx);

        // As the main window does: the interface font size is this window's too.
        window.set_rem_size(Workspace::rem_size(cx));

        let background = cx.colors().background;
        let ui_font = self.ui_font.font(cx);
        let body = self
            .view
            .update(cx, |view, cx| view.render_window_body(window, cx));

        div()
            .id("settings-window-root")
            .map(rgitui_ui::track_presses)
            .track_focus(&self.focus)
            .map(|el| {
                keymap::bind_actions(el, "SettingsWindow", &["Menu"], cx, Self::dispatch_command)
            })
            // Tab and Shift+Tab walk the window's controls in order: the page
            // list, then every field, toggle, dropdown and button on the page.
            // Nothing else here binds Tab, and the window holds only this page.
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                let modifiers = keystroke.modifiers;
                if keystroke.key != "tab"
                    || modifiers.control
                    || modifiers.alt
                    || modifiers.platform
                {
                    return;
                }
                if modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.stop_propagation();
            })
            .v_flex()
            .size_full()
            .font(ui_font)
            .bg(background)
            .when(crate::title_bar::draws_window_caption(window), |el| {
                el.child(
                    crate::TitleBar::window_caption(crate::settings_window_title())
                        .on_close(cx.listener(|this, _, window, cx| this.close(window, cx))),
                )
            })
            // No footer: the window has a title bar with a close button, and
            // Esc closes it too.
            .child(div().flex_1().min_h_0().child(body))
    }
}
