//! The Appearance page of the settings window: appearance mode and themes,
//! accent colour, fonts, density, the commit graph's look, motion, and theme
//! editing and import.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, App, ClickEvent, Context, ElementId, Entity, FontWeight, PathPromptOptions,
    SharedString, Task,
};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::{
    AppSettings, AppearanceMode, Compactness, GraphNodeStyle, GraphStyle, SettingsState,
};
use rgitui_theme::typography::{DEFAULT_CODE_FONT, MAX_CODE_FONT_SIZE, MIN_CODE_FONT_SIZE};
use rgitui_theme::{
    hex_to_hsla_strict, hsla_to_hex, rems_from_px, resolve_theme_name, ActiveTheme, Appearance,
    Color, StyledExt, Theme, ThemeChoice, ThemeState,
};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, Icon, IconName, IconSize, Label, Select, SelectEvent,
    SelectOption, TextInput, TextInputEvent,
};

use super::events::SettingsViewEvent;
use super::view::SettingsView;
use super::{SettingsWindowAction, SettingsWindowActionGlobal};
use crate::ui_font::DEFAULT_UI_FONT;
use crate::ToastKind;

/// Smallest and largest interface font size.
const MIN_UI_FONT_SIZE: u32 = 8;
const MAX_UI_FONT_SIZE: u32 = 24;

/// Families shipped with the app, listed first in the font pickers.
const BUNDLED_UI_FONTS: &[&str] = &[DEFAULT_UI_FONT];
const BUNDLED_CODE_FONTS: &[&str] = &[DEFAULT_CODE_FONT, "JetBrains Mono"];

/// Accent colours offered besides the theme's own.
const ACCENT_SWATCHES: &[&str] = &[
    "#3b82f6", "#8b5cf6", "#ec4899", "#ef4444", "#f97316", "#eab308", "#22c55e", "#14b8a6",
];

/// The Appearance page's own controls.
pub(super) struct AppearanceState {
    ui_font_select: Entity<Select>,
    code_font_select: Entity<Select>,
    accent_input: Entity<TextInput>,
    /// The hex field holds something that is not a colour.
    accent_invalid: bool,
    /// Every family the platform has, once listed in the background.
    installed_fonts: Vec<String>,
    _list_fonts: Task<()>,
}

/// `#rrggbb` for a colour typed as `#rgb`, `rgb`, `#rrggbb` or `rrggbb`;
/// `None` for anything else. Alpha is not accepted: an accent is opaque.
pub(super) fn normalize_accent(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let digits = trimmed.trim_start_matches('#').len();
    if digits != 3 && digits != 6 {
        return None;
    }
    hex_to_hsla_strict(trimmed).map(hsla_to_hex)
}

/// Whether a family's name says it is fixed width. The platforms list names
/// only, and measuring each family would mean loading every font installed.
pub(super) fn looks_monospace(family: &str) -> bool {
    const WORDS: &[&str] = &[
        "mono",
        "monospace",
        "monospaced",
        "code",
        "console",
        "consolas",
        "courier",
        "fixed",
        "hack",
        "inconsolata",
        "iosevka",
        "lilex",
        "menlo",
        "monaco",
        "monaspace",
        "nerd",
        "terminal",
        "typewriter",
    ];
    family
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .any(|word| WORDS.contains(&word.as_str()) || word.ends_with("mono"))
}

/// The families a font picker offers: the bundled ones first, then every
/// installed family, with the configured one kept even when it is missing
/// so the picker can show what is set. For code the fixed-width families come
/// before the rest.
pub(super) fn font_choices(
    bundled: &[&str],
    installed: &[String],
    configured: &str,
    for_code: bool,
) -> Vec<String> {
    let mut choices: Vec<String> = bundled.iter().map(|family| family.to_string()).collect();
    let (first, rest): (Vec<_>, Vec<_>) = installed
        .iter()
        .partition(|family| !for_code || looks_monospace(family));
    for family in first.into_iter().chain(rest) {
        if !choices.contains(family) {
            choices.push(family.clone());
        }
    }
    let configured = configured.trim();
    if !configured.is_empty() && !choices.iter().any(|family| family == configured) {
        choices.insert(bundled.len(), configured.to_string());
    }
    choices
}

/// The picker id for a font setting: empty (the default) when the setting is
/// empty or names the default family.
pub(super) fn font_setting_id(setting: &str, default: &str) -> String {
    let setting = setting.trim();
    if setting.is_empty() || setting == default {
        String::new()
    } else {
        setting.to_string()
    }
}

fn set_font_options(
    select: &Entity<Select>,
    bundled: &[&str],
    installed: &[String],
    configured: &str,
    default: &str,
    cx: &mut App,
) {
    let for_code = default == DEFAULT_CODE_FONT;
    let options = font_choices(bundled, installed, configured, for_code)
        .into_iter()
        .map(|family| {
            if family == default {
                SelectOption::new("", family).detail(t!("settings.appearance.fonts.default"))
            } else {
                SelectOption::new(family.clone(), family)
            }
        })
        .collect();
    let selected = SharedString::from(font_setting_id(configured, default));
    select.update(cx, |select, cx| {
        select.set_options(options, cx);
        select.set_selected(Some(selected), cx);
    });
}

/// Change the settings and write them out. The theme and the code font follow
/// on their own: `rgitui_theme::follow_settings` observes the settings.
fn update_settings(cx: &mut App, change: impl FnOnce(&mut AppSettings)) {
    cx.update_global::<SettingsState, _>(|state, _| {
        change(state.settings_mut());
        if let Err(e) = state.save() {
            log::error!("Failed to save settings: {}", e);
        }
    });
}

impl AppearanceState {
    pub(super) fn new(settings: &AppSettings, cx: &mut Context<SettingsView>) -> Self {
        let ui_font_select = cx.new(|cx| {
            let mut select = Select::new("ui-font-select", cx);
            select.set_full_width(true, cx);
            select
        });
        let code_font_select = cx.new(|cx| {
            let mut select = Select::new("code-font-select", cx);
            select.set_full_width(true, cx);
            select
        });
        set_font_options(
            &ui_font_select,
            BUNDLED_UI_FONTS,
            &[],
            &settings.ui_font,
            DEFAULT_UI_FONT,
            cx,
        );
        set_font_options(
            &code_font_select,
            BUNDLED_CODE_FONTS,
            &[],
            &settings.code_font,
            DEFAULT_CODE_FONT,
            cx,
        );
        cx.subscribe(
            &ui_font_select,
            |_: &mut SettingsView, _, event: &SelectEvent, cx| {
                if let SelectEvent::Changed(id) = event {
                    let family = id.to_string();
                    update_settings(cx, move |s| s.ui_font = family);
                    cx.notify();
                }
            },
        )
        .detach();
        cx.subscribe(
            &code_font_select,
            |_: &mut SettingsView, _, event: &SelectEvent, cx| {
                if let SelectEvent::Changed(id) = event {
                    let family = id.to_string();
                    update_settings(cx, move |s| s.code_font = family);
                    cx.notify();
                }
            },
        )
        .detach();

        let accent_input = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("settings.appearance.accent.placeholder"));
            if !settings.accent_color.is_empty() {
                input.set_text(&settings.accent_color, cx);
            }
            input
        });
        cx.subscribe(
            &accent_input,
            |this: &mut SettingsView, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit | TextInputEvent::Blurred) {
                    let text = input.read(cx).text().to_string();
                    this.commit_accent_text(&text, cx);
                }
            },
        )
        .detach();

        // Listing the platform's fonts asks the OS about every installed
        // family, so it runs in the background; the pickers offer the
        // bundled families until it finishes.
        let text_system = cx.text_system().clone();
        let list_fonts = cx.spawn(async move |this, cx| {
            let names = cx
                .background_executor()
                .spawn(async move { text_system.all_font_names() })
                .await;
            this.update(cx, |this, cx| {
                this.appearance.installed_fonts = names;
                this.refresh_font_options(cx);
            })
            .ok();
        });

        Self {
            ui_font_select,
            code_font_select,
            accent_input,
            accent_invalid: false,
            installed_fonts: Vec::new(),
            _list_fonts: list_fonts,
        }
    }
}

impl SettingsView {
    /// Rebuild the font pickers' options: after the installed fonts are
    /// listed, and when the language changes (the "Default" detail is
    /// translated).
    pub(super) fn refresh_font_options(&mut self, cx: &mut Context<Self>) {
        let (ui_font, code_font) = {
            let settings = cx.global::<SettingsState>().settings();
            (settings.ui_font.clone(), settings.code_font.clone())
        };
        let installed = self.appearance.installed_fonts.clone();
        set_font_options(
            &self.appearance.ui_font_select,
            BUNDLED_UI_FONTS,
            &installed,
            &ui_font,
            DEFAULT_UI_FONT,
            cx,
        );
        set_font_options(
            &self.appearance.code_font_select,
            BUNDLED_CODE_FONTS,
            &installed,
            &code_font,
            DEFAULT_CODE_FONT,
            cx,
        );
    }

    fn commit_accent_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            self.set_accent(String::new(), cx);
            return;
        }
        match normalize_accent(text) {
            Some(hex) => self.set_accent(hex, cx),
            None => {
                self.appearance.accent_invalid = true;
                cx.notify();
            }
        }
    }

    fn set_accent(&mut self, hex: String, cx: &mut Context<Self>) {
        self.appearance.accent_invalid = false;
        let shown = hex.clone();
        self.appearance
            .accent_input
            .update(cx, |input, cx| input.set_text(shown, cx));
        update_settings(cx, move |s| s.accent_color = hex);
        cx.notify();
    }

    fn set_appearance_mode(&mut self, mode: AppearanceMode, cx: &mut Context<Self>) {
        update_settings(cx, |s| s.appearance_mode = mode);
        cx.notify();
    }

    /// Use `name` for `appearance`, and show it now.
    fn pick_theme(&mut self, appearance: Appearance, name: String, cx: &mut Context<Self>) {
        let stored = name.clone();
        update_settings(cx, move |s| {
            match appearance {
                Appearance::Light => s.light_theme = stored.clone(),
                Appearance::Dark => s.dark_theme = stored.clone(),
            }
            s.theme = stored;
        });
        cx.emit(SettingsViewEvent::ThemeChanged(name.clone()));
        SettingsWindowActionGlobal::try_send(cx, SettingsWindowAction::ThemeChanged(name));
        cx.notify();
    }

    fn set_code_font_size(&mut self, size: u32, cx: &mut Context<Self>) {
        update_settings(cx, move |s| s.code_font_size = size);
        cx.notify();
    }

    fn toggle_code_ligatures(&mut self, cx: &mut Context<Self>) {
        update_settings(cx, |s| s.code_font_ligatures = !s.code_font_ligatures);
        cx.notify();
    }

    /// Ask for a Zed theme file and add every theme in it as a user theme.
    fn import_zed_theme(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("settings.appearance.import.prompt")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let imported = cx
                .background_executor()
                .spawn(async move {
                    let json = std::fs::read_to_string(&path)?;
                    let themes = rgitui_theme::zed_import::themes_from_zed_json(&json)?;
                    for theme in &themes {
                        rgitui_theme::json_theme::save_theme_to_file(theme)?;
                    }
                    anyhow::Ok(themes)
                })
                .await;
            this.update(cx, |_, cx| match imported {
                Ok(themes) => {
                    let count = themes.len();
                    cx.update_global::<ThemeState, _>(|state, _| {
                        state.add_themes(themes.into_iter().map(Arc::new));
                    });
                    rgitui_theme::reapply_settings_theme(cx);
                    SettingsWindowActionGlobal::try_send(
                        cx,
                        SettingsWindowAction::Toast(
                            ToastKind::Success,
                            tp!("settings.appearance.import.done", count).to_string(),
                        ),
                    );
                    cx.notify();
                }
                Err(e) => {
                    SettingsWindowActionGlobal::try_send(
                        cx,
                        SettingsWindowAction::Toast(
                            ToastKind::Error,
                            t!("settings.appearance.import.failed", error = e).to_string(),
                        ),
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// The themes of one appearance, the one in use for it marked.
    fn theme_list(
        &self,
        appearance: Appearance,
        settings: &AppSettings,
        columns: u16,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors().clone();
        let auto = settings.appearance_mode == AppearanceMode::Auto;
        let available: Vec<Arc<Theme>> = cx.global::<ThemeState>().available_themes().to_vec();
        let choice = ThemeChoice {
            mode: match appearance {
                Appearance::Light => AppearanceMode::Light,
                Appearance::Dark => AppearanceMode::Dark,
            },
            ..ThemeChoice::from_settings(settings)
        };
        let current = resolve_theme_name(&choice, appearance, &available);
        let (title, when_used) = match appearance {
            Appearance::Light => (
                t!("settings.appearance.theme.light"),
                t!("settings.appearance.theme.light.when_used"),
            ),
            Appearance::Dark => (
                t!("settings.appearance.theme.dark"),
                t!("settings.appearance.theme.dark.when_used"),
            ),
        };

        let id = match appearance {
            Appearance::Light => "theme-options-light",
            Appearance::Dark => "theme-options-dark",
        };
        let names = available
            .iter()
            .filter(|theme| theme.appearance == appearance)
            .map(|theme| theme.name.clone())
            .collect();
        let mut list = Self::radio_group(
            div()
                .id(id)
                .grid()
                .grid_cols(columns)
                .gap_0p5()
                .p(px(1.))
                .rounded_medium(),
            names,
            current.clone(),
            move |this, name, cx| this.pick_theme(appearance, name, cx),
            cx,
        );
        for (idx, theme) in available
            .iter()
            .filter(|theme| theme.appearance == appearance)
            .enumerate()
        {
            let is_selected = theme.name == current;
            let name = theme.name.clone();
            // A preview of the theme itself — its panel, text, accent and an
            // added-file colour — so the list compares without applying each.
            let swatch = div()
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .gap_0p5()
                .px_1()
                .h(rems_from_px(18.))
                .rounded_small()
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.panel_background)
                .child(div().size(px(6.)).rounded_full().bg(theme.colors.text))
                .child(div().size(px(6.)).rounded_full().bg(theme.colors.accent))
                .child(div().size(px(6.)).rounded_full().bg(theme.colors.vc_added));
            let id = match appearance {
                Appearance::Light => "theme-option-light",
                Appearance::Dark => "theme-option-dark",
            };
            list = list.child(
                div()
                    .id(ElementId::NamedInteger(id.into(), idx as u64))
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .h(rems_from_px(30.))
                    .px_2()
                    .gap_2()
                    .rounded_medium()
                    .cursor_pointer()
                    .when(is_selected, |el| el.bg(colors.ghost_element_selected))
                    .when(!is_selected, |el| {
                        el.hover(|s| s.bg(colors.ghost_element_hover))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pick_theme(appearance, name.clone(), cx);
                    }))
                    .child(swatch)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(theme.name.clone()).body().truncate()),
                    )
                    .when(is_selected, |el| {
                        el.child(
                            Icon::new(IconName::Check)
                                .size(IconSize::Small)
                                .color(Color::Accent),
                        )
                    }),
            );
        }
        div()
            .v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(Label::new(title).body().weight(FontWeight::MEDIUM))
            .when(auto, |el| {
                el.child(Label::new(when_used).caption().color(Color::Muted))
            })
            .child(list)
    }

    fn accent_card(&self, settings: &AppSettings, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let current = settings.accent_color.trim().to_lowercase();
        let ring = colors.text;

        // The theme's own accent, as it is without an override.
        let theme_accent = {
            let active = cx.theme().name.clone();
            cx.global::<ThemeState>()
                .available_themes()
                .iter()
                .find(|theme| theme.name == active)
                .map(|theme| theme.colors.accent)
                .unwrap_or(colors.accent)
        };
        let swatch = |id: ElementId, color: gpui::Hsla, selected: bool| {
            div()
                .id(id)
                .size(px(24.))
                .p(px(2.))
                .rounded_full()
                .cursor_pointer()
                .border_2()
                .border_color(if selected {
                    ring
                } else {
                    gpui::transparent_black()
                })
                .child(div().size_full().rounded_full().bg(color))
        };

        let mut accents = vec![String::new()];
        accents.extend(ACCENT_SWATCHES.iter().map(|hex| hex.to_string()));
        let mut swatches = Self::radio_group(
            div()
                .id("accent-swatches")
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .p(px(2.))
                .rounded_medium(),
            accents,
            current.clone(),
            Self::set_accent,
            cx,
        );
        swatches = swatches.child(
            swatch(
                "accent-theme-default".into(),
                theme_accent,
                current.is_empty(),
            )
            .tooltip(rgitui_ui::Tooltip::text(t!(
                "settings.appearance.accent.theme_default"
            )))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.set_accent(String::new(), cx);
            })),
        );
        for (idx, hex) in ACCENT_SWATCHES.iter().enumerate() {
            let Some(color) = hex_to_hsla_strict(hex) else {
                continue;
            };
            let selected = current == *hex;
            let hex = hex.to_string();
            swatches = swatches.child(
                swatch(
                    ElementId::NamedInteger("accent-swatch".into(), idx as u64),
                    color,
                    selected,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_accent(hex.clone(), cx);
                })),
            );
        }
        let swatches = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(swatches)
            .child(
                div()
                    .w(rems_from_px(120.))
                    .child(self.appearance.accent_input.clone()),
            );

        let mut card = Self::setting_card(cx).child(Self::setting_label(
            t!("settings.appearance.accent.title"),
            t!("settings.appearance.accent.description"),
        ));
        card = card.child(swatches);
        if self.appearance.accent_invalid {
            card = card.child(
                Label::new(t!("settings.appearance.accent.invalid"))
                    .caption()
                    .color(Color::Error),
            );
        }
        card
    }

    fn fonts_card(&self, settings: &AppSettings, cx: &mut Context<Self>) -> impl IntoElement {
        let ligatures = settings.code_font_ligatures;
        let code_size = settings.code_font_size;
        Self::setting_card(cx)
            .child(Label::new(t!("settings.appearance.fonts.title")).title())
            .child(Self::setting_row(
                t!("settings.appearance.fonts.ui_font"),
                None,
                div()
                    .w(rems_from_px(240.))
                    .child(self.appearance.ui_font_select.clone()),
            ))
            .child(Self::setting_row(
                t!("settings.font_size.title"),
                None,
                Self::stepper(
                    "ui-font-size",
                    self.font_size.to_string(),
                    (
                        self.font_size <= MIN_UI_FONT_SIZE,
                        self.font_size >= MAX_UI_FONT_SIZE,
                    ),
                    |this, step, cx| {
                        this.font_size = this
                            .font_size
                            .saturating_add_signed(step)
                            .clamp(MIN_UI_FONT_SIZE, MAX_UI_FONT_SIZE);
                        this.save_settings(cx);
                    },
                    cx,
                ),
            ))
            .child(Self::section_divider(cx))
            .child(Self::setting_row(
                t!("settings.appearance.fonts.code_font"),
                None,
                div()
                    .w(rems_from_px(240.))
                    .child(self.appearance.code_font_select.clone()),
            ))
            .child(Self::setting_row(
                t!("settings.appearance.fonts.code_size"),
                None,
                Self::stepper(
                    "code-font-size",
                    code_size.to_string(),
                    (
                        code_size <= MIN_CODE_FONT_SIZE,
                        code_size >= MAX_CODE_FONT_SIZE,
                    ),
                    move |this, step, cx| {
                        let size = code_size
                            .saturating_add_signed(step)
                            .clamp(MIN_CODE_FONT_SIZE, MAX_CODE_FONT_SIZE);
                        this.set_code_font_size(size, cx)
                    },
                    cx,
                ),
            ))
            .child(Self::toggle_row(
                "code-ligatures-toggle",
                t!("settings.appearance.fonts.ligatures"),
                Some(t!("settings.appearance.fonts.ligatures.description")),
                ligatures,
                |this, cx| this.toggle_code_ligatures(cx),
                cx,
            ))
    }

    fn layout_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let reduce_motion = self.reduce_motion;
        let show_subject = self.show_subject_column;
        Self::setting_card(cx)
            .child(Self::setting_row(
                t!("settings.ui_density.title"),
                None,
                self.pill_group(
                    "ui-density",
                    &[
                        (Compactness::Compact, t!("settings.ui_density.compact")),
                        (Compactness::Default, t!("settings.ui_density.default")),
                        (
                            Compactness::Comfortable,
                            t!("settings.ui_density.comfortable"),
                        ),
                    ],
                    self.compactness,
                    |this, value, cx| {
                        this.compactness = value;
                        this.save_settings(cx);
                    },
                    cx,
                ),
            ))
            .child(Self::section_divider(cx))
            .child(Self::setting_row(
                t!("settings.graph.title"),
                None,
                self.pill_group(
                    "graph-style",
                    &[
                        (GraphStyle::Rails, t!("settings.graph.rails")),
                        (GraphStyle::Curved, t!("settings.graph.curved")),
                        (GraphStyle::Angular, t!("settings.graph.angular")),
                    ],
                    self.graph_style,
                    |this, value, cx| {
                        this.graph_style = value;
                        this.save_settings(cx);
                    },
                    cx,
                ),
            ))
            .child(Self::setting_row(
                t!("settings.graph.nodes.title"),
                Some(t!("settings.graph.nodes.description")),
                self.pill_group(
                    "graph-node-style",
                    &[
                        (
                            GraphNodeStyle::Avatars,
                            t!("graph.display.node_style.avatars"),
                        ),
                        (GraphNodeStyle::Dots, t!("graph.display.node_style.dots")),
                    ],
                    self.graph_node_style,
                    |this, value, cx| {
                        this.graph_node_style = value;
                        this.save_settings(cx);
                    },
                    cx,
                ),
            ))
            .child(Self::toggle_row(
                "show-subject-toggle",
                t!("settings.show_subject.title"),
                None,
                show_subject,
                |this, cx| {
                    this.show_subject_column = !this.show_subject_column;
                    this.save_settings(cx);
                },
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(Self::toggle_row(
                "reduce-motion-toggle",
                t!("settings.reduce_motion.title"),
                Some(t!("settings.reduce_motion.description")),
                reduce_motion,
                |this, cx| {
                    this.reduce_motion = !this.reduce_motion;
                    this.save_settings(cx);
                },
                cx,
            ))
    }

    fn theme_tools_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Self::setting_card(cx)
            .child(Self::setting_row(
                t!("settings.appearance.theme_editor.label"),
                Some(t!("settings.appearance.theme_editor.description")),
                Button::new(
                    "open-theme-editor",
                    t!("settings.appearance.theme_editor.button"),
                )
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    SettingsWindowActionGlobal::try_send(cx, SettingsWindowAction::OpenThemeEditor);
                })),
            ))
            .child(Self::section_divider(cx))
            .child(Self::setting_row(
                t!("settings.appearance.import.title"),
                Some(t!("settings.appearance.import.description")),
                Button::new("import-zed-theme", t!("settings.appearance.import.button"))
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Outlined)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.import_zed_theme(cx);
                    })),
            ))
    }

    /// `wide` when the page has room for two columns of theme names.
    pub(super) fn render_appearance_section(
        &self,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = cx.global::<SettingsState>().settings().clone();
        let mode = settings.appearance_mode;

        let mode_card = Self::setting_card(cx).child(Self::setting_row(
            t!("settings.appearance.mode.label"),
            Some(t!("settings.appearance.mode.description")),
            self.pill_group(
                "appearance-mode",
                &[
                    (AppearanceMode::Auto, t!("settings.appearance.mode.auto")),
                    (AppearanceMode::Light, t!("settings.appearance.mode.light")),
                    (AppearanceMode::Dark, t!("settings.appearance.mode.dark")),
                ],
                mode,
                |this, mode, cx| this.set_appearance_mode(mode, cx),
                cx,
            ),
        ));

        let lists = match mode {
            AppearanceMode::Auto => vec![Appearance::Light, Appearance::Dark],
            AppearanceMode::Light => vec![Appearance::Light],
            AppearanceMode::Dark => vec![Appearance::Dark],
        };
        let mut themes = div()
            .flex()
            .when(!wide, |el| el.flex_col())
            .items_start()
            .w_full()
            .gap(px(16.));
        // With both lists shown they share the row; one alone gets both columns.
        let columns = if wide && lists.len() == 1 { 2 } else { 1 };
        for appearance in lists {
            themes = themes.child(self.theme_list(appearance, &settings, columns, cx));
        }
        let theme_card = mode_card.child(Self::section_divider(cx)).child(themes);

        div()
            .v_flex()
            .w_full()
            .gap(px(16.))
            .child(theme_card)
            .child(self.accent_card(&settings, cx))
            .child(self.fonts_card(&settings, cx))
            .child(self.layout_card(cx))
            .child(self.theme_tools_card(cx))
            .child(self.render_language_card(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accent_is_accepted_in_short_or_long_hex_with_or_without_a_hash() {
        assert_eq!(normalize_accent("#ABC").as_deref(), Some("#aabbcc"));
        assert_eq!(normalize_accent(" 3b82f6 ").as_deref(), Some("#3b82f6"));
        assert_eq!(normalize_accent("#3b82f680"), None, "no alpha");
        assert_eq!(normalize_accent("blue"), None);
        assert_eq!(normalize_accent(""), None);
    }

    #[test]
    fn every_offered_accent_swatch_is_a_valid_colour() {
        for hex in ACCENT_SWATCHES {
            assert_eq!(normalize_accent(hex).as_deref(), Some(*hex));
        }
    }

    #[test]
    fn font_choices_put_bundled_families_first_and_keep_a_missing_configured_one() {
        let installed = vec!["Arial".to_string(), "Lilex".to_string()];
        assert_eq!(
            font_choices(&["Lilex", "JetBrains Mono"], &installed, "", false),
            ["Lilex", "JetBrains Mono", "Arial"]
        );
        assert_eq!(
            font_choices(&["Lilex"], &installed, "Gone Mono", false),
            ["Lilex", "Gone Mono", "Arial"]
        );
        assert_eq!(
            font_choices(&["Lilex"], &installed, "Arial", false),
            ["Lilex", "Arial"]
        );
    }

    #[test]
    fn the_code_font_picker_lists_fixed_width_families_first() {
        let installed: Vec<String> = ["Arial", "Courier New", "DejaVu Sans", "DejaVu Sans Mono"]
            .map(String::from)
            .into();
        assert_eq!(
            font_choices(&["Lilex"], &installed, "", true),
            [
                "Lilex",
                "Courier New",
                "DejaVu Sans Mono",
                "Arial",
                "DejaVu Sans"
            ]
        );
        for family in ["PT Mono", "Fira Code", "SF Mono", "UbuntuMono Nerd Font"] {
            assert!(looks_monospace(family), "{family}");
        }
        for family in ["Monotype Corsiva", "Barcode Sans", "Codec Pro"] {
            assert!(!looks_monospace(family), "{family}");
        }
    }

    #[test]
    fn the_default_family_and_an_empty_setting_share_the_default_entry() {
        assert_eq!(font_setting_id("", DEFAULT_UI_FONT), "");
        assert_eq!(font_setting_id(DEFAULT_UI_FONT, DEFAULT_UI_FONT), "");
        assert_eq!(font_setting_id(" Arial ", DEFAULT_UI_FONT), "Arial");
    }
}
