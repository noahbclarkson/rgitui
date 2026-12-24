use gpui::prelude::*;
use gpui::{
    div, px, App, ClickEvent, Decorations, FontFallbacks, MouseButton, MouseDownEvent,
    MouseMoveEvent, SharedString, Window, WindowControlArea,
};
use rgitui_i18n::t;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Icon, IconName, IconSize, KeyBinding, Label, LabelSize, Tooltip, WindowControl,
    WindowControlType,
};

use crate::keymap;
use crate::CommandId;

/// Whether the main window draws its own caption.
///
/// On Windows the system caption would stack a second bar, carrying nothing
/// but the app name and the window buttons, on top of the title bar below.
/// The window is created with a transparent title bar instead (see
/// `rgitui::main`), and this title bar becomes the caption: it marks itself as
/// the drag area and draws the minimise, maximise and close buttons, which the
/// platform still hit-tests as caption buttons, so snap layouts, double-click
/// to maximise and the system menu keep working.
pub const CLIENT_CAPTION: bool = cfg!(target_os = "windows");

/// Whether `window` has no caption unless the app draws one: always on
/// Windows, and on Linux where the compositor leaves decorations to the app,
/// as GNOME does on Wayland. Only known once the window is open.
pub(crate) fn draws_window_caption(window: &Window) -> bool {
    CLIENT_CAPTION || matches!(window.window_decorations(), Decorations::Client { .. })
}

/// The settings window's title: the platform's window title and, where the
/// app draws the caption, the text in it. One string so the two cannot drift.
pub fn settings_window_title() -> SharedString {
    t!("title_bar.settings_window")
}

/// Height of the title bar, and of the caption buttons drawn in it.
const TITLE_BAR_HEIGHT: f32 = 34.0;

/// Width of a Windows caption button, the size the system draws them at.
const CAPTION_BUTTON_WIDTH: f32 = 46.0;

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Which side panels are hidden, for the title bar's layout toggles.
#[derive(Debug, Clone, Copy, Default)]
pub struct PanelToggles {
    pub sidebar_hidden: bool,
    pub right_panel_hidden: bool,
}

/// The application title bar.
#[derive(IntoElement)]
pub struct TitleBar {
    /// The open workspace's name; clicking it opens the switcher.
    workspace_name: Option<SharedString>,
    repo_name: Option<SharedString>,
    branch_name: Option<SharedString>,
    has_changes: bool,
    head_detached: bool,
    repo_state_label: Option<SharedString>,
    on_workspace_click: Option<ClickHandler>,
    on_repo_click: Option<ClickHandler>,
    on_branch_click: Option<ClickHandler>,
    on_home_click: Option<ClickHandler>,
    on_open_repo_click: Option<ClickHandler>,
    on_settings_click: Option<ClickHandler>,
    on_commands_click: Option<ClickHandler>,
    on_help_click: Option<ClickHandler>,
    panel_toggles: Option<(PanelToggles, ClickHandler, ClickHandler)>,
    /// Shown in place of the repository and branch by a window that is not
    /// the workspace (the settings window).
    window_title: Option<SharedString>,
    /// Replaces what the close button drawn on Linux does.
    on_close: Option<ClickHandler>,
    /// Whether to show the command palette and help hints.
    hints: bool,
}

impl TitleBar {
    pub fn new(repo_name: impl Into<SharedString>, branch_name: impl Into<SharedString>) -> Self {
        Self {
            repo_name: Some(repo_name.into()),
            branch_name: Some(branch_name.into()),
            ..Self::home()
        }
    }

    /// A title bar with no repository, for the home screen.
    pub fn home() -> Self {
        Self {
            workspace_name: None,
            repo_name: None,
            branch_name: None,
            has_changes: false,
            head_detached: false,
            repo_state_label: None,
            on_workspace_click: None,
            on_repo_click: None,
            on_branch_click: None,
            on_home_click: None,
            on_open_repo_click: None,
            on_settings_click: None,
            on_commands_click: None,
            on_help_click: None,
            panel_toggles: None,
            window_title: None,
            on_close: None,
            hints: true,
        }
    }

    /// The open workspace, as a control that opens the workspace switcher.
    pub fn workspace(
        mut self,
        name: Option<SharedString>,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.workspace_name = name;
        self.on_workspace_click = Some(Box::new(on_click));
        self
    }

    /// Leaves out the repository name, for a workspace already named after
    /// its one repository: the name would only be said twice.
    pub fn hide_repo_name(mut self) -> Self {
        self.repo_name = None;
        self
    }

    /// The Home and Open Repository buttons. Home is left out where it would
    /// lead nowhere: on the home screen itself.
    pub fn navigation(
        mut self,
        show_home: bool,
        on_home: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_open_repo: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_home_click = show_home.then(|| Box::new(on_home) as ClickHandler);
        self.on_open_repo_click = Some(Box::new(on_open_repo));
        self
    }

    /// The Settings button, for the home screen: with a repository open it is
    /// in the toolbar.
    pub fn on_settings(
        mut self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_settings_click = Some(Box::new(on_click));
        self
    }

    /// What the Commands and Help hints do when clicked.
    pub fn on_hints(
        mut self,
        on_commands: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_help: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_commands_click = Some(Box::new(on_commands));
        self.on_help_click = Some(Box::new(on_help));
        self
    }

    /// Buttons that show and hide the sidebar and the right column.
    pub fn panel_toggles(
        mut self,
        state: PanelToggles,
        on_sidebar: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_right_panel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.panel_toggles = Some((state, Box::new(on_sidebar), Box::new(on_right_panel)));
        self
    }

    /// The caption of a secondary window: its title as the drag area and the
    /// caption buttons, nothing else. Only needed where
    /// [`draws_window_caption`] says so; elsewhere the platform draws it.
    pub fn window_caption(title: impl Into<SharedString>) -> Self {
        Self {
            window_title: Some(title.into()),
            hints: false,
            ..Self::home()
        }
    }

    /// What the close button drawn on Linux does, for a window with something
    /// to save first. The Windows button goes through the system's own close.
    pub fn on_close(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Box::new(handler));
        self
    }

    pub fn has_changes(mut self, has_changes: bool) -> Self {
        self.has_changes = has_changes;
        self
    }

    pub fn head_detached(mut self, detached: bool) -> Self {
        self.head_detached = detached;
        self
    }

    pub fn repo_state(mut self, label: impl Into<SharedString>) -> Self {
        self.repo_state_label = Some(label.into());
        self
    }

    pub fn on_repo_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_repo_click = Some(Box::new(handler));
        self
    }

    pub fn on_branch_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_branch_click = Some(Box::new(handler));
        self
    }

    fn render_separator(colors: &rgitui_theme::ThemeColors) -> gpui::Div {
        div()
            .w(px(1.))
            .h(px(14.))
            .rounded(px(0.5))
            .bg(colors.border_variant)
    }

    /// A `key — what it does` hint, with the keystroke read from the keymap,
    /// that runs the command when clicked.
    ///
    /// Returns nothing when the command is unbound, so removing a binding in
    /// `keymap.json` removes the hint rather than leaving a lie in the title bar.
    fn render_keyboard_hint(
        id: &'static str,
        command: CommandId,
        label_text: SharedString,
        on_click: Option<ClickHandler>,
        colors: &rgitui_theme::ThemeColors,
        cx: &App,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let key = keymap::shortcut(command, cx)?;
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let mut hint = div()
            .id(id)
            .h_flex()
            .h(rgitui_theme::rems_from_px(22.))
            .px(px(4.))
            .gap_1()
            .rounded_medium()
            .child(KeyBinding::new(key).chip())
            .child(
                Label::new(label_text)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        if let Some(handler) = on_click {
            hint = hint
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_click(handler);
        }
        Some(hint)
    }

    /// The open workspace's name and a chevron: the way to the switcher.
    fn render_workspace_button(
        name: SharedString,
        on_click: Option<ClickHandler>,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let mut button = div()
            .id("title-workspace")
            .h_flex()
            .h(rgitui_theme::rems_from_px(22.))
            .px(px(6.))
            .gap(px(5.))
            .min_w_0()
            .rounded_medium()
            .child(
                Icon::new(IconName::Workspace)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(name)
                    .size(LabelSize::Small)
                    .weight(gpui::FontWeight::MEDIUM)
                    .truncate(),
            )
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            );
        if let Some(handler) = on_click {
            button = button
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .tooltip(keymap::command_tooltip(
                    t!("title_bar.switch_workspace.tooltip"),
                    CommandId::SwitchWorkspace,
                ))
                .on_click(handler);
        }
        button
    }

    /// A small icon button in the title bar.
    fn render_icon_button(
        id: &'static str,
        icon: IconName,
        tooltip: impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static,
        on_click: ClickHandler,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .size(rgitui_theme::rems_from_px(24.))
            .rounded_medium()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .tooltip(tooltip)
            .on_click(on_click)
            .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
    }

    /// The repository name. Clicking it opens the repository picker, the way
    /// Zed's project name opens recent projects.
    fn render_repo_button(
        name: SharedString,
        on_click: Option<ClickHandler>,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let mut button = div()
            .id("title-repo")
            .h_flex()
            .h(rgitui_theme::rems_from_px(22.))
            .px(px(6.))
            .gap(px(5.))
            .min_w_0()
            .rounded_medium()
            .child(
                Icon::new(IconName::Folder)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(name).size(LabelSize::Small).truncate());
        if let Some(handler) = on_click {
            button = button
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .tooltip(keymap::command_tooltip(
                    t!("title_bar.switch_repo.tooltip"),
                    CommandId::OpenRepo,
                ))
                .on_click(handler);
        }
        button
    }

    fn render_branch_pill(
        branch_name: SharedString,
        head_detached: bool,
        has_changes: bool,
        on_click: Option<ClickHandler>,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let branch_color = if head_detached {
            Color::Warning
        } else {
            Color::Accent
        };
        let hover_bg = colors.ghost_element_active;
        let pressed_bg = colors.element_active;
        let tooltip = if head_detached {
            t!("workspace.detached.title", commit = branch_name)
        } else {
            t!("title_bar.branch.tooltip", branch = branch_name)
        };

        let mut pill = div()
            .id("title-branch-pill")
            .h_flex()
            .h(rgitui_theme::rems_from_px(22.))
            .px(px(8.))
            .gap(px(4.))
            .min_w_0()
            .rounded_medium()
            .bg(colors.ghost_element_hover)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(pressed_bg))
            .tooltip(Tooltip::text(tooltip))
            .child(
                Icon::new(IconName::GitBranch)
                    .size(IconSize::Small)
                    .color(branch_color),
            )
            .child(
                Label::new(branch_name)
                    .size(LabelSize::Small)
                    .color(branch_color)
                    .truncate(),
            )
            .when(head_detached, |el| {
                el.child(
                    Label::new(t!("title_bar.detached"))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .when(has_changes && !head_detached, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(colors.vc_modified),
                )
            });
        if let Some(handler) = on_click {
            pill = pill.on_click(handler);
        }
        pill
    }

    /// The minimise, maximise and close buttons of a Windows caption.
    ///
    /// They carry no click handlers: each is registered as the matching caption
    /// area, so the system answers the click — and shows the snap layouts
    /// flyout over the maximise button — exactly as it does for its own
    /// caption. `occlude` keeps the title bar's drag area from claiming them.
    fn render_caption_buttons(window: &Window, cx: &App) -> gpui::Div {
        // Segoe Fluent Icons ships with Windows 11; Windows 10 has the same
        // glyphs at the same code points in Segoe MDL2 Assets.
        let mut glyph_font = gpui::font("Segoe Fluent Icons");
        glyph_font.fallbacks = Some(FontFallbacks::from_fonts(vec![
            "Segoe MDL2 Assets".to_string()
        ]));

        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let text = colors.text;
        let close_bg = cx.status().error;

        let button = |id: &'static str, glyph: &'static str, area: WindowControlArea| {
            let is_close = area == WindowControlArea::Close;
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .w(px(CAPTION_BUTTON_WIDTH))
                .h_full()
                .text_size(px(10.))
                .text_color(colors.icon_muted)
                .map(|el| {
                    if is_close {
                        // The platform convention: a red close button with a
                        // white glyph, whatever the theme.
                        el.hover(move |s| s.bg(close_bg).text_color(gpui::white()))
                            .active(move |s| {
                                s.bg(close_bg.opacity(0.8))
                                    .text_color(gpui::white().opacity(0.8))
                            })
                    } else {
                        el.hover(move |s| s.bg(hover_bg).text_color(text))
                            .active(move |s| s.bg(active_bg).text_color(text))
                    }
                })
                .window_control_area(area)
                .child(glyph)
        };

        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .h_full()
            .font(glyph_font)
            .child(button(
                "caption-minimize",
                "\u{e921}",
                WindowControlArea::Min,
            ))
            .child(if window.is_maximized() {
                button("caption-restore", "\u{e923}", WindowControlArea::Max)
            } else {
                button("caption-maximize", "\u{e922}", WindowControlArea::Max)
            })
            .child(button(
                "caption-close",
                "\u{e8bb}",
                WindowControlArea::Close,
            ))
    }
}

/// Keeps a press on an interactive part of the title bar for that control.
///
/// Over the drag area the press arrives as a caption press; unless something
/// handles it, the system takes it as the start of a window move and the
/// control under the pointer never sees its click.
fn claim_presses<E: InteractiveElement>(element: E) -> E {
    element.on_mouse_down(
        MouseButton::Left,
        |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation(),
    )
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors().clone();

        let mut bar = div()
            .id("title-bar")
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(rgitui_theme::rems_from_px(TITLE_BAR_HEIGHT))
            .bg(colors.title_bar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .when(CLIENT_CAPTION, |el| {
                el.window_control_area(WindowControlArea::Drag)
            });

        // On Linux with server decorations, the WM owns the window controls so we
        // don't render them here. On client decorations we render them.
        if matches!(window.window_decorations(), Decorations::Client { .. }) {
            // The move starts once the pointer moves with the button down, not
            // on the press: the compositor takes the pointer over from there.
            let pressed = window.use_keyed_state("title-bar-pressed", cx, |_, _| false);
            let pressed_on_move = pressed.clone();
            bar = bar
                .on_mouse_down(MouseButton::Left, move |_: &MouseDownEvent, _, cx| {
                    pressed.update(cx, |pressed, _| *pressed = true);
                })
                .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                    let was_pressed =
                        pressed_on_move.update(cx, |pressed, _| std::mem::take(pressed));
                    if was_pressed && event.pressed_button == Some(MouseButton::Left) {
                        window.start_window_move();
                    }
                });

            // Window controls on the left (Linux CSD convention)
            bar = bar.child(claim_presses(
                div()
                    .h_flex()
                    .pl(px(8.))
                    .gap(px(4.))
                    .child(WindowControl::new(
                        "minimize",
                        WindowControlType::Minimize,
                        cx,
                    ))
                    .child(WindowControl::new(
                        "maximize",
                        if window.is_maximized() {
                            WindowControlType::Restore
                        } else {
                            WindowControlType::Maximize
                        },
                        cx,
                    ))
                    .child(
                        WindowControl::new("close", WindowControlType::Close, cx)
                            .on_close(self.on_close),
                    ),
            ));
        }

        let mut identity = div().h_flex().min_w_0().pl(px(12.)).gap(px(6.)).child(
            Icon::new(IconName::GitCommit)
                .size(IconSize::Small)
                .color(Color::Accent),
        );

        let has_workspace = self.workspace_name.is_some();
        if let Some(workspace_name) = self.workspace_name {
            identity = identity.child(claim_presses(Self::render_workspace_button(
                workspace_name,
                self.on_workspace_click,
                &colors,
            )));
        }

        if let Some(repo_name) = self.repo_name {
            if has_workspace {
                identity = identity.child(
                    Label::new(SharedString::new_static("/"))
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                );
            }
            identity = identity.child(claim_presses(Self::render_repo_button(
                repo_name,
                self.on_repo_click,
                &colors,
            )));
        } else if !has_workspace {
            let title = self
                .window_title
                .unwrap_or_else(|| SharedString::new_static("rgitui"));
            identity = identity.child(
                Label::new(title)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
            );
        }

        if let Some(branch_name) = self.branch_name {
            identity = identity
                .child(Self::render_separator(&colors))
                .child(claim_presses(Self::render_branch_pill(
                    branch_name,
                    self.head_detached,
                    self.has_changes,
                    self.on_branch_click,
                    &colors,
                )));
        }

        if let Some(state_label) = self.repo_state_label {
            identity = identity.child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .h(rgitui_theme::rems_from_px(20.))
                    .px(px(6.))
                    .gap(px(4.))
                    .rounded_small()
                    .bg(cx.status().warning_background)
                    .child(
                        Icon::new(IconName::FileConflict)
                            .size(IconSize::XSmall)
                            .color(Color::Warning),
                    )
                    .child(
                        Label::new(state_label)
                            .size(LabelSize::XSmall)
                            .color(Color::Warning)
                            .weight(gpui::FontWeight::SEMIBOLD),
                    ),
            );
        }

        bar = bar.child(identity).child(div().flex_1().min_w(px(16.)));

        let mut controls = div().h_flex().flex_shrink_0().gap(px(2.)).pr(px(8.));
        if let Some(on_home) = self.on_home_click {
            controls = controls.child(claim_presses(Self::render_icon_button(
                "title-home",
                IconName::Home,
                keymap::command_tooltip(t!("title_bar.home.tooltip"), CommandId::WorkspaceHome),
                on_home,
                &colors,
            )));
        }
        if let Some(on_open) = self.on_open_repo_click {
            controls = controls.child(claim_presses(Self::render_icon_button(
                "title-open-repo",
                IconName::Plus,
                keymap::command_tooltip(t!("title_bar.open_repo.tooltip"), CommandId::OpenRepo),
                on_open,
                &colors,
            )));
        }
        if let Some(on_settings) = self.on_settings_click {
            controls = controls.child(claim_presses(Self::render_icon_button(
                "title-settings",
                IconName::Settings,
                keymap::command_tooltip(t!("toolbar.settings.tooltip"), CommandId::Settings),
                on_settings,
                &colors,
            )));
        }
        if let Some((state, on_sidebar, on_right)) = self.panel_toggles {
            controls = controls
                .child(div().w(px(6.)))
                .child(claim_presses(Self::render_icon_button(
                    "title-toggle-sidebar",
                    IconName::PanelLeft,
                    keymap::command_tooltip(
                        if state.sidebar_hidden {
                            t!("title_bar.show_sidebar.tooltip")
                        } else {
                            t!("title_bar.hide_sidebar.tooltip")
                        },
                        CommandId::ToggleSidebar,
                    ),
                    on_sidebar,
                    &colors,
                )))
                .child(claim_presses(Self::render_icon_button(
                    "title-toggle-right-panel",
                    IconName::PanelRight,
                    keymap::command_tooltip(
                        if state.right_panel_hidden {
                            t!("title_bar.show_right_panel.tooltip")
                        } else {
                            t!("title_bar.hide_right_panel.tooltip")
                        },
                        CommandId::ToggleRightPanel,
                    ),
                    on_right,
                    &colors,
                )));
        }
        bar = bar.child(controls);

        if self.hints {
            bar = bar.child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .pr(px(10.))
                    .children(
                        Self::render_keyboard_hint(
                            "title-commands",
                            CommandId::CommandPalette,
                            t!("title_bar.commands"),
                            self.on_commands_click,
                            &colors,
                            cx,
                        )
                        .map(claim_presses),
                    )
                    .children(
                        Self::render_keyboard_hint(
                            "title-help",
                            CommandId::Shortcuts,
                            t!("title_bar.help"),
                            self.on_help_click,
                            &colors,
                            cx,
                        )
                        .map(claim_presses),
                    ),
            );
        }

        if CLIENT_CAPTION && !window.is_fullscreen() {
            bar = bar.child(Self::render_caption_buttons(window, cx));
        }

        bar
    }
}
