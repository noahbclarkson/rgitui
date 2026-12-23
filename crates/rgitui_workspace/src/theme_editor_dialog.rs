//! The theme editor: edit a theme's palette and see the window follow.
//!
//! The editor edits the palette a theme is designed from (surfaces, borders,
//! text levels, accent, status and version-control colours) and derives the
//! rest, as the built-in themes do. Every valid edit is shown at once in the
//! window behind; Cancel puts the configured theme back. Saving writes a user
//! theme under the name in the Name field. A built-in is never overwritten:
//! editing one saves a copy, and "Reset to Built-in" removes a user theme that
//! shadows a built-in of the same name.

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle, SharedString, Window,
};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::contrast::contrast_ratio;
use rgitui_theme::json_theme::{delete_theme_file, save_theme_to_file};
use rgitui_theme::{
    builtin_theme, hex_to_hsla_strict, hsla_to_hex, is_builtin_theme, rems_from_px, ActiveTheme,
    Appearance, Color, StyledExt, Theme, ThemePalette, ThemeState,
};
use rgitui_ui::{
    overlay, overlay_card, Button, ButtonSize, ButtonStyle, Icon, IconButton, IconName, IconSize,
    Label, OverlayHeader, OverlayPlacement, Scrollbar, TextInput, TextInputEvent, Tooltip,
};

use crate::keymap;
use crate::CommandId;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum ThemeEditorEvent {
    Saved(Arc<Theme>),
    Closed,
}

/// Width of the column of colour names.
const LABEL_WIDTH: f32 = 170.;

/// The groups the palette's fields are shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Surfaces,
    Text,
    Status,
    VersionControl,
}

impl Section {
    const ALL: [Section; 4] = [
        Section::Surfaces,
        Section::Text,
        Section::Status,
        Section::VersionControl,
    ];

    fn title(self) -> SharedString {
        match self {
            Section::Surfaces => t!("theme_editor.section.surfaces"),
            Section::Text => t!("theme_editor.section.text"),
            Section::Status => t!("theme_editor.section.status"),
            Section::VersionControl => t!("theme_editor.section.version_control"),
        }
    }
}

/// One editable palette colour.
struct PaletteField {
    label: &'static str,
    section: Section,
    get: fn(&ThemePalette) -> Hsla,
    set: fn(&mut ThemePalette, Hsla),
    /// The colour is text, which is adjusted when it cannot be read on the
    /// theme's surfaces.
    read: bool,
}

fn palette_fields() -> Vec<PaletteField> {
    use Section::*;
    let field = |label, section, get, set, read| PaletteField {
        label,
        section,
        get,
        set,
        read,
    };
    vec![
        field(
            key!("theme_editor.background"),
            Surfaces,
            |p| p.background,
            |p, v| p.background = v,
            false,
        ),
        field(
            key!("theme_editor.surface"),
            Surfaces,
            |p| p.surface,
            |p, v| p.surface = v,
            false,
        ),
        field(
            key!("theme_editor.panel"),
            Surfaces,
            |p| p.panel,
            |p, v| p.panel = v,
            false,
        ),
        field(
            key!("theme_editor.elevated"),
            Surfaces,
            |p| p.elevated,
            |p, v| p.elevated = v,
            false,
        ),
        field(
            key!("theme_editor.border"),
            Surfaces,
            |p| p.border,
            |p, v| p.border = v,
            false,
        ),
        field(
            key!("theme_editor.border_variant"),
            Surfaces,
            |p| p.border_variant,
            |p, v| p.border_variant = v,
            false,
        ),
        field(
            key!("theme_editor.text"),
            Text,
            |p| p.text,
            |p, v| p.text = v,
            true,
        ),
        field(
            key!("theme_editor.text_muted"),
            Text,
            |p| p.text_muted,
            |p, v| p.text_muted = v,
            true,
        ),
        field(
            key!("theme_editor.placeholder"),
            Text,
            |p| p.text_placeholder,
            |p, v| p.text_placeholder = v,
            true,
        ),
        field(
            key!("theme_editor.text_disabled"),
            Text,
            |p| p.text_disabled,
            |p, v| p.text_disabled = v,
            false,
        ),
        field(
            key!("theme_editor.accent"),
            Text,
            |p| p.accent,
            |p, v| p.accent = v,
            true,
        ),
        field(
            key!("theme_editor.error"),
            Status,
            |p| p.error,
            |p, v| p.error = v,
            true,
        ),
        field(
            key!("theme_editor.warning"),
            Status,
            |p| p.warning,
            |p, v| p.warning = v,
            true,
        ),
        field(
            key!("theme_editor.success"),
            Status,
            |p| p.success,
            |p, v| p.success = v,
            true,
        ),
        field(
            key!("theme_editor.info"),
            Status,
            |p| p.info,
            |p, v| p.info = v,
            true,
        ),
        field(
            key!("theme_editor.added"),
            VersionControl,
            |p| p.added,
            |p, v| p.added = v,
            true,
        ),
        field(
            key!("theme_editor.modified"),
            VersionControl,
            |p| p.modified,
            |p, v| p.modified = v,
            true,
        ),
        field(
            key!("theme_editor.deleted"),
            VersionControl,
            |p| p.deleted,
            |p, v| p.deleted = v,
            true,
        ),
        field(
            key!("theme_editor.conflict"),
            VersionControl,
            |p| p.conflict,
            |p, v| p.conflict = v,
            true,
        ),
        field(
            key!("theme_editor.renamed"),
            VersionControl,
            |p| p.renamed,
            |p, v| p.renamed = v,
            true,
        ),
        field(
            key!("theme_editor.untracked"),
            VersionControl,
            |p| p.untracked,
            |p, v| p.untracked = v,
            true,
        ),
    ]
}

/// The child of the editor's body that holds field `index`: below the name,
/// the fields before it and the headings down to its own section's.
fn body_row(index: usize, section: Section) -> usize {
    1 + index + section as usize + 1
}

/// The lowest contrast `color` has against the surfaces text is drawn on.
fn lowest_contrast(color: Hsla, palette: &ThemePalette) -> f32 {
    [
        palette.background,
        palette.surface,
        palette.panel,
        palette.elevated,
    ]
    .into_iter()
    .map(|ground| contrast_ratio(color, ground))
    .fold(f32::INFINITY, f32::min)
}

/// The name a save writes: what was typed (or the theme's own name when the
/// field is empty), turned into a copy's name when it would overwrite a
/// built-in theme.
fn save_name(
    typed: &str,
    current: &str,
    is_builtin: impl Fn(&str) -> bool,
    copy_name: impl Fn(&str) -> String,
) -> String {
    let typed = typed.trim();
    let name = if typed.is_empty() { current } else { typed };
    if is_builtin(name) {
        copy_name(name)
    } else {
        name.to_string()
    }
}

/// A theme name for a copy of `name`.
fn copy_name(name: &str) -> String {
    t!("theme_editor.copy_name", name = name).to_string()
}

/// The outcome of the last save or reset, kept as data and worded in
/// `render` so it follows a language change.
enum SaveStatus {
    Saved {
        name: String,
        invalid_count: usize,
    },
    SaveFailed(String),
    /// Another user theme has this name; saving again replaces it.
    WouldReplace(String),
    Reset(String),
    ResetFailed(String),
}

pub struct ThemeEditorDialog {
    visible: bool,
    /// The theme as opened or last saved: its name, appearance and colours
    /// for fields left empty or invalid.
    base: Arc<Theme>,
    focus_handle: FocusHandle,
    fields: Vec<PaletteField>,
    name_input: Entity<TextInput>,
    inputs: Vec<Entity<TextInput>>,
    invalid: Vec<usize>,
    save_status: Option<SaveStatus>,
    needs_focus: bool,
    scroll: ScrollHandle,
}

impl ThemeEditorDialog {
    pub fn new_for_active_theme(cx: &mut Context<Self>) -> Self {
        let theme = Self::active_base_theme(cx);
        Self::new(theme, cx)
    }

    /// The active theme as it is in the theme list: without an accent
    /// override, which is a setting rather than part of the theme.
    fn active_base_theme(cx: &Context<Self>) -> Arc<Theme> {
        let state = cx.global::<ThemeState>();
        let active = state.theme();
        state
            .available_themes()
            .iter()
            .find(|theme| theme.name == active.name)
            .cloned()
            .unwrap_or_else(|| active.clone())
    }

    pub fn show_for_active_theme(&mut self, cx: &mut Context<Self>) {
        self.base = Self::active_base_theme(cx);
        self.load_theme(cx);
        self.save_status = None;
        self.needs_focus = true;
        self.visible = true;
        cx.notify();
    }

    pub fn new(theme: Arc<Theme>, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(TextInput::new);
        cx.subscribe(&name_input, |this: &mut Self, _, event, cx| {
            // The question was about the name as it was.
            if let (TextInputEvent::Changed(_), Some(SaveStatus::WouldReplace(_))) =
                (event, &this.save_status)
            {
                this.save_status = None;
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            visible: false,
            base: theme,
            focus_handle: cx.focus_handle(),
            fields: palette_fields(),
            name_input,
            inputs: Vec::new(),
            invalid: Vec::new(),
            save_status: None,
            needs_focus: false,
            scroll: ScrollHandle::new(),
        };
        this.load_theme(cx);
        this
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Close without saving, putting the configured theme back in place of
    /// the live preview.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        rgitui_theme::reapply_settings_theme(cx);
        cx.emit(ThemeEditorEvent::Closed);
        cx.notify();
    }

    /// Fill the name and colour fields from `self.base`.
    fn load_theme(&mut self, cx: &mut Context<Self>) {
        let name = if is_builtin_theme(&self.base.name) {
            copy_name(&self.base.name)
        } else {
            self.base.name.clone()
        };
        self.name_input
            .update(cx, |input, cx| input.set_text(name, cx));
        let palette = self.base.palette();
        self.inputs = self
            .fields
            .iter()
            .map(|field| {
                let hex = hsla_to_hex((field.get)(&palette));
                cx.new(|cx| {
                    let mut input = TextInput::new(cx);
                    input.set_text(hex, cx);
                    input
                })
            })
            .collect();
        for (index, input) in self.inputs.iter().enumerate() {
            cx.subscribe(
                input,
                move |this: &mut Self, input, event: &TextInputEvent, cx| {
                    this.on_field_event(index, input, event, cx);
                },
            )
            .detach();
        }
        self.invalid.clear();
    }

    /// The palette the fields describe; a field that is empty or not a
    /// colour keeps the base theme's value and is listed in the second half.
    fn read_palette(&self, cx: &Context<Self>) -> (ThemePalette, Vec<usize>) {
        let mut palette = self.base.palette();
        let mut invalid = Vec::new();
        for (index, field) in self.fields.iter().enumerate() {
            let text = self.inputs[index].read(cx).text().trim().to_string();
            if text.is_empty() {
                continue;
            }
            match hex_to_hsla_strict(&text) {
                Some(color) => (field.set)(&mut palette, color),
                None => invalid.push(index),
            }
        }
        (palette, invalid)
    }

    /// Show the edited theme in the window behind.
    fn preview(&mut self, cx: &mut Context<Self>) {
        let (palette, _) = self.read_palette(cx);
        let theme = Theme::from_palette(self.base.name.clone(), self.base.appearance, &palette);
        cx.update_global::<ThemeState, _>(|state, _| state.set_active_theme(Arc::new(theme)));
        cx.refresh_windows();
    }

    /// A colour field is flagged when the user leaves it holding something
    /// that is not a colour; it clears as soon as what is typed parses. A
    /// half-typed `#1e1e2` is not an error yet. Every valid edit previews.
    fn on_field_event(
        &mut self,
        index: usize,
        input: Entity<TextInput>,
        event: &TextInputEvent,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).text().trim().to_string();
        let valid = text.is_empty() || hex_to_hsla_strict(&text).is_some();
        let invalid = match event {
            TextInputEvent::Changed(_) if valid => false,
            TextInputEvent::Blurred if !valid => true,
            _ => return,
        };
        self.invalid.retain(|i| *i != index);
        if invalid {
            self.invalid.push(index);
        }
        input.update(cx, |e, cx| e.set_invalid(invalid, cx));
        if valid {
            self.preview(cx);
        }
        cx.notify();
    }

    /// Runs a keyboard command scoped to `ThemeEditor`.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            CommandId::Confirm => self.save(cx),
            CommandId::ThemeEditorNextField => self.advance_focus(false, window, cx),
            CommandId::ThemeEditorPrevField => self.advance_focus(true, window, cx),
            _ => cx.propagate(),
        }
    }

    /// Tab and Shift+Tab: through every field and on to the buttons,
    /// wrapping inside the editor.
    fn advance_focus(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        crate::dialog_frame::step_focus_within(&self.focus_handle, reverse, window, cx);
        let focused =
            |input: &Entity<TextInput>| input.read(cx).focus_handle(cx).is_focused(window);
        if focused(&self.name_input) {
            self.scroll.scroll_to_item(0);
        } else if let Some(index) = self.inputs.iter().position(focused) {
            self.scroll
                .scroll_to_item(body_row(index, self.fields[index].section));
        }
    }

    /// Put a copy's name in the Name field, so Save writes a new theme.
    fn duplicate(&mut self, cx: &mut Context<Self>) {
        let typed = self.name_input.read(cx).text().trim().to_string();
        let current = if typed.is_empty() {
            self.base.name.clone()
        } else {
            typed
        };
        let name = copy_name(&current);
        self.name_input
            .update(cx, |input, cx| input.set_text(name, cx));
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (palette, invalid) = self.read_palette(cx);
        for (index, input) in self.inputs.iter().enumerate() {
            let flagged = invalid.contains(&index);
            input.update(cx, |e, cx| e.set_invalid(flagged, cx));
        }
        let invalid_count = invalid.len();
        self.invalid = invalid;

        let typed = self.name_input.read(cx).text().to_string();
        let name = save_name(&typed, &self.base.name, is_builtin_theme, copy_name);
        let confirmed =
            matches!(&self.save_status, Some(SaveStatus::WouldReplace(asked)) if *asked == name);
        let taken = name != self.base.name
            && cx
                .global::<ThemeState>()
                .available_themes()
                .iter()
                .any(|theme| theme.name == name);
        if taken && !confirmed {
            self.save_status = Some(SaveStatus::WouldReplace(name));
            cx.notify();
            return;
        }
        let theme = Theme::from_palette(name, self.base.appearance, &palette);
        let write = cx
            .background_executor()
            .spawn(async move { save_theme_to_file(&theme).map(|_| theme) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| match result {
                Ok(theme) => this.saved(Arc::new(theme), invalid_count, cx),
                Err(e) => {
                    this.save_status = Some(SaveStatus::SaveFailed(e.to_string()));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Add the saved theme to the list and make it the theme for its
    /// appearance, so it stays in use after the editor closes.
    fn saved(&mut self, theme: Arc<Theme>, invalid_count: usize, cx: &mut Context<Self>) {
        let name = theme.name.clone();
        let appearance = theme.appearance;
        cx.update_global::<ThemeState, _>(|state, _| state.add_themes([theme.clone()]));
        cx.update_global::<SettingsState, _>(|state, _| {
            let settings = state.settings_mut();
            match appearance {
                Appearance::Light => settings.light_theme = name.clone(),
                Appearance::Dark => settings.dark_theme = name.clone(),
            }
            settings.theme = name.clone();
            if let Err(e) = state.save() {
                log::error!("Failed to save settings: {}", e);
            }
        });
        rgitui_theme::reapply_settings_theme(cx);
        self.base = theme.clone();
        self.name_input
            .update(cx, |input, cx| input.set_text(name.clone(), cx));
        self.save_status = Some(SaveStatus::Saved {
            name,
            invalid_count,
        });
        cx.emit(ThemeEditorEvent::Saved(theme));
        cx.notify();
    }

    /// Remove the user theme that replaces a built-in of the same name and
    /// show the built-in as shipped.
    fn reset_to_builtin(&mut self, cx: &mut Context<Self>) {
        let name = self.base.name.clone();
        let Some(builtin) = builtin_theme(&name) else {
            return;
        };
        let file_name = name.clone();
        let delete = cx
            .background_executor()
            .spawn(async move { delete_theme_file(&file_name) });
        cx.spawn(async move |this, cx| {
            let result = delete.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        cx.update_global::<ThemeState, _>(|state, _| state.remove_theme(&name));
                        this.base = Arc::new(builtin);
                        this.load_theme(cx);
                        rgitui_theme::reapply_settings_theme(cx);
                        this.preview(cx);
                        this.save_status = Some(SaveStatus::Reset(name));
                    }
                    Err(e) => this.save_status = Some(SaveStatus::ResetFailed(e.to_string())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn status_line(&self) -> (SharedString, Color) {
        match &self.save_status {
            Some(SaveStatus::SaveFailed(error)) => (
                t!("theme_editor.save_failed", error = error.clone()),
                Color::Error,
            ),
            Some(SaveStatus::WouldReplace(name)) => (
                t!("theme_editor.name_taken", name = name.clone()),
                Color::Warning,
            ),
            Some(SaveStatus::Saved {
                name,
                invalid_count: 0,
            }) => (
                t!("theme_editor.saved", name = name.clone()),
                Color::Success,
            ),
            Some(SaveStatus::Saved {
                name,
                invalid_count,
            }) => (
                tp!(
                    "theme_editor.saved_partly",
                    *invalid_count,
                    name = name.clone()
                ),
                Color::Warning,
            ),
            Some(SaveStatus::Reset(name)) => (
                t!("theme_editor.reset_done", name = name.clone()),
                Color::Success,
            ),
            Some(SaveStatus::ResetFailed(error)) => (
                t!("theme_editor.reset_failed", error = error.clone()),
                Color::Error,
            ),
            None => (t!("theme_editor.hint"), Color::Placeholder),
        }
    }

    fn render_field(
        &self,
        index: usize,
        palette: &ThemePalette,
        used: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();
        let field = &self.fields[index];
        let input = &self.inputs[index];
        let color = (field.get)(palette);
        let adjusted = field.read && hsla_to_hex((field.get)(used)) != hsla_to_hex(color);
        let warning = adjusted.then(|| {
            let ratio = lowest_contrast(color, palette);
            t!("theme_editor.low_contrast", ratio = format!("{ratio:.1}"))
        });
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .py(px(2.))
            .child(
                div().w(rems_from_px(LABEL_WIDTH)).min_w_0().child(
                    Label::new(rgitui_i18n::translate(field.label))
                        .body()
                        .truncate(),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .size(rems_from_px(24.))
                    .rounded_small()
                    .border_1()
                    .border_color(colors.border)
                    .bg(color),
            )
            .child(
                div()
                    .w(rems_from_px(140.))
                    .code_font_family(cx)
                    .child(input.clone()),
            )
            .when_some(warning, |row, warning| {
                row.child(
                    div()
                        .id(gpui::ElementId::NamedInteger(
                            "theme-editor-contrast".into(),
                            index as u64,
                        ))
                        .child(
                            Icon::new(IconName::AlertTriangle)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                        .tooltip(Tooltip::text(warning)),
                )
            })
    }
}

impl EventEmitter<ThemeEditorEvent> for ThemeEditorDialog {}

impl Render for ThemeEditorDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("theme-editor").into_any_element();
        }

        // Focus the name field the first time the dialog renders after
        // opening, so typing and Tab work without a click.
        if self.needs_focus {
            self.needs_focus = false;
            let handle = self.name_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        }

        let colors = cx.colors().clone();
        let (palette, _) = self.read_palette(cx);
        let subtitle = match self.base.appearance {
            Appearance::Dark => t!("theme_editor.subtitle.dark", name = self.base.name.clone()),
            Appearance::Light => t!("theme_editor.subtitle.light", name = self.base.name.clone()),
        };
        let can_reset = is_builtin_theme(&self.base.name);

        let name_row = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(rems_from_px(LABEL_WIDTH))
                    .child(Label::new(t!("theme_editor.name")).body()),
            )
            .child(div().flex_1().min_w_0().child(self.name_input.clone()))
            .child(
                Button::new("theme-editor-duplicate", t!("theme_editor.duplicate"))
                    .style(ButtonStyle::Outlined)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.duplicate(cx))),
            )
            .when(can_reset, |row| {
                row.child(
                    Button::new("theme-editor-reset", t!("theme_editor.reset"))
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Compact)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.reset_to_builtin(cx)),
                        ),
                )
            });

        // What the window shows for these colours, once text that could not
        // be read has been adjusted.
        let derived = Theme::from_palette("", self.base.appearance, &palette);
        let used = ThemePalette {
            accent: derived.colors.text_accent,
            ..derived.palette()
        };
        // Every row is a direct child, so the scroll handle can bring the
        // one Tab moved to into view; see `body_row`.
        let mut body = div()
            .id("theme-editor-body")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_4()
            .py_3()
            .gap_1()
            .child(name_row);
        for section in Section::ALL {
            body = body.child(
                div()
                    .flex_none()
                    .pt_4()
                    .child(Label::new(section.title()).caption().color(Color::Muted)),
            );
            for index in (0..self.fields.len()).filter(|i| self.fields[*i].section == section) {
                body = body.child(self.render_field(index, &palette, &used, cx));
            }
        }

        let (status_text, status_color) = self.status_line();
        let footer = div()
            .id("theme-editor-footer")
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(colors.border)
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(status_text)
                        .caption()
                        .color(status_color)
                        .truncate(),
                ),
            )
            .child(
                Button::new("btn-cancel", t!("common.cancel"))
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx))),
            )
            .child(
                Button::new(
                    "btn-save",
                    if matches!(self.save_status, Some(SaveStatus::WouldReplace(_))) {
                        t!("theme_editor.replace")
                    } else {
                        t!("theme_editor.save")
                    },
                )
                .style(ButtonStyle::Primary)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
            );

        let card = overlay_card("theme-editor-modal", cx)
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "ThemeEditor",
                    &["Menu", "ThemeEditor"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .w(px(720.))
            .h(px(600.))
            .child(
                OverlayHeader::new(t!("theme_editor.title"))
                    .icon(IconName::Edit)
                    .description(subtitle)
                    .divider()
                    .end(
                        IconButton::new("theme-editor-close", IconName::X)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .tooltip(t!("common.close"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(body)
                    .child(
                        Scrollbar::vertical("theme-editor-scrollbar", self.scroll.clone())
                            .overlay(),
                    ),
            )
            .child(footer);

        // No click-outside dismiss here, unlike the small dialogs: a stray
        // click would throw away every colour edited so far. Cancel and Esc
        // are deliberate.
        overlay("theme-editor-backdrop", OverlayPlacement::Center, card).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(name: &str) -> String {
        format!("{name} Copy")
    }

    #[test]
    fn saving_a_builtin_writes_a_copy_instead() {
        let builtin = |name: &str| name == "Catppuccin Mocha";
        assert_eq!(
            save_name("Catppuccin Mocha", "Catppuccin Mocha", builtin, copy),
            "Catppuccin Mocha Copy"
        );
        assert_eq!(
            save_name("My Theme", "Catppuccin Mocha", builtin, copy),
            "My Theme"
        );
    }

    #[test]
    fn an_empty_name_keeps_the_themes_own() {
        let none = |_: &str| false;
        assert_eq!(save_name("  ", "Mine", none, copy), "Mine");
    }

    #[test]
    fn every_palette_colour_has_exactly_one_field() {
        let fields = palette_fields();
        let mut palette = rgitui_theme::builtin_theme("Catppuccin Mocha")
            .expect("built in")
            .palette();
        // Give every field its own colour; if two fields wrote the same slot,
        // reading them back would not return what each was given.
        for (i, field) in fields.iter().enumerate() {
            (field.set)(
                &mut palette,
                Hsla {
                    h: i as f32 / 64.0,
                    s: 0.5,
                    l: 0.5,
                    a: 1.0,
                },
            );
        }
        for (i, field) in fields.iter().enumerate() {
            assert_eq!((field.get)(&palette).h, i as f32 / 64.0, "{}", field.label);
        }
    }

    #[test]
    fn contrast_is_measured_against_the_faintest_surface() {
        let palette = rgitui_theme::builtin_theme("Catppuccin Mocha")
            .expect("built in")
            .palette();
        let lowest = lowest_contrast(palette.text, &palette);
        assert!(lowest <= contrast_ratio(palette.text, palette.background));
        assert!(lowest >= rgitui_theme::contrast::MIN_TEXT_CONTRAST);
    }

    #[test]
    fn every_field_has_its_own_row_in_the_order_the_body_lists_them() {
        let fields = palette_fields();
        // The body lists the sections in order and each one's fields in turn,
        // so the rows only match if the fields come sorted by section.
        let sections: Vec<usize> = fields.iter().map(|field| field.section as usize).collect();
        assert!(sections.is_sorted());
        assert_eq!(body_row(0, fields[0].section), 2);
        let last = fields.len() - 1;
        assert_eq!(
            body_row(last, fields[last].section),
            last + 1 + Section::ALL.len()
        );
    }
}
