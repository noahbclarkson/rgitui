//! The keyboard shortcut reference, rendered from the keymap in force.
//!
//! Nothing here is a literal list of shortcuts. Every row comes from
//! [`crate::keymap::summary`]: the keystroke is what the user's `keymap.json`
//! actually produced, a binding the user supplied is tinted and says so on
//! hover, and a binding that was dropped — because two of theirs collided, or
//! because a keystroke now belongs to another command — is shown as a warning
//! on the row it affects. Opening this sheet is therefore how a user finds out
//! *which* of their bindings was ignored and why.
//!
//! The sheet is read to look a keystroke up, so it is laid out for scanning:
//! groups named for where the keys work, one line per command with a short
//! name, and the key caps at the right edge. The detail that only matters when
//! something is surprising — the full description, the key context a group is
//! scoped to, a panel binding taking a keystroke from a global one — is on
//! hover rather than in the way. Commands with no binding are left out until
//! the user filters, at which point every command can be found.

use std::collections::HashMap;
use std::sync::OnceLock;

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle, FontWeight,
    MouseButton, Render, SharedString, Window,
};
use rgitui_i18n::{key, t, tp};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Button, ButtonSize, ButtonStyle, EnterFrom, Icon, IconButton, IconName, IconSize,
    KeyBinding, Label, LabelSize, MotionExt, TextInput, TextInputEvent, Tooltip,
};

use crate::keymap::{self, CommandBindings, CommandGroup, KeymapSummary, NoteSeverity};
use crate::CommandId;

#[derive(Debug, Clone)]
pub enum ShortcutsHelpEvent {
    Dismissed,
    /// The user asked to edit `keymap.json`; the workspace opens it.
    OpenKeymapFile,
}

pub struct ShortcutsHelp {
    visible: bool,
    focus_handle: FocusHandle,
    filter: Entity<TextInput>,
    /// Set when the sheet is opened without a `Window`, so the next render
    /// focuses the filter.
    pending_focus: bool,
}

impl EventEmitter<ShortcutsHelpEvent> for ShortcutsHelp {}

impl ShortcutsHelp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("shortcuts.filter.placeholder"));
            input.set_clear_on_escape(true);
            input
        });
        cx.subscribe(&filter, |_, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Changed(_) = event {
                cx.notify();
            }
        })
        .detach();

        Self {
            visible: false,
            focus_handle: cx.focus_handle(),
            filter,
            pending_focus: false,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_visible(cx);
        if self.visible {
            self.pending_focus = false;
            self.filter
                .update(cx, |filter, cx| filter.focus(window, cx));
        }
    }

    /// Toggles the sheet from a call site with no `Window`; the filter takes
    /// focus on the next render.
    pub fn toggle_visible(&mut self, cx: &mut Context<Self>) {
        self.visible = !self.visible;
        if self.visible {
            self.pending_focus = true;
            self.filter.update(cx, |filter, cx| filter.clear(cx));
        }
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        cx.emit(ShortcutsHelpEvent::Dismissed);
        cx.notify();
    }

    /// Runs a keyboard command scoped to `ShortcutsHelp`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }

    /// One command on one line: its short name, a warning or note marker when
    /// there is something to know, and its key caps.
    fn render_command(entry: &CommandBindings, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let warnings: Vec<SharedString> = entry
            .messages(NoteSeverity::Warning)
            .into_iter()
            .map(|message| SharedString::from(message.to_owned()))
            .collect();
        let infos = entry.messages(NoteSeverity::Info).join("\n\n");
        let bound = !entry.bindings.is_empty();
        let id = entry.command;

        let mut keycaps = div().flex().flex_row().items_center().flex_none().gap_1();
        let mut seen: Vec<&str> = Vec::new();
        for binding in &entry.bindings {
            // `down` and `j` in two contexts are still one thing to press.
            if seen.contains(&binding.display.as_str()) {
                continue;
            }
            seen.push(binding.display.as_str());
            let user = binding.is_user_defined();
            let cap = div()
                .id(ElementId::Name(
                    format!("keycap-{}-{}", id.as_str(), seen.len()).into(),
                ))
                .child(
                    KeyBinding::new(binding.display.clone())
                        .color(if user { Color::Info } else { Color::Muted })
                        .chip(),
                )
                .when(user, |cap| {
                    cap.tooltip(Tooltip::text(t!("shortcuts.user_binding")))
                });
            keycaps = keycaps.child(cap);
        }
        if !bound {
            keycaps = keycaps.child(
                Label::new(keymap::display::UNBOUND)
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
            );
        }

        let headline = div()
            .id(ElementId::Name(format!("shortcut-{}", id.as_str()).into()))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .min_h(px(26.))
            .px_1p5()
            .gap_2()
            .rounded(px(4.))
            .hover(move |style| style.bg(hover_bg))
            .tooltip(Tooltip::text(SharedString::from(id.description())))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(command_title(id))
                        .size(LabelSize::Small)
                        .color(if bound { Color::Default } else { Color::Muted })
                        .truncate(),
                ),
            )
            .when(!warnings.is_empty(), |row| {
                row.child(
                    Icon::new(IconName::AlertTriangle)
                        .size(IconSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .when(!infos.is_empty(), |row| {
                row.child(
                    div()
                        .id(ElementId::Name(
                            format!("shortcut-note-{}", id.as_str()).into(),
                        ))
                        .child(
                            Icon::new(IconName::Info)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .tooltip(Tooltip::text(SharedString::from(infos))),
                )
            })
            .child(keycaps);

        // A warning is something the user has to fix, so it stays in view
        // under the row it affects.
        div()
            .v_flex()
            .w_full()
            .child(headline)
            .children(warnings.into_iter().map(|warning| {
                div().pl_1p5().pb_1().child(
                    Label::new(warning)
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            }))
    }

    fn render_group(
        group: &CommandGroup,
        rows: &[&CommandBindings],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .v_flex()
            .w_full()
            .gap_px()
            .child(
                div()
                    .id(ElementId::Name(
                        format!("shortcut-group-{}", group.view).into(),
                    ))
                    .pb_1()
                    .px_1p5()
                    .tooltip(Tooltip::text(SharedString::from(group.description())))
                    .child(
                        Label::new(group_title(group.view))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .children(rows.iter().map(|entry| Self::render_command(entry, cx)))
    }

    /// A line summarising what is unusual about the keymap, or `None` when
    /// nothing is: the defaults are not worth a sentence.
    fn subtitle(summary: &KeymapSummary) -> Option<SharedString> {
        let user_bindings = summary.user_binding_count();
        let warnings = summary.warning_count();
        match (user_bindings, warnings) {
            (0, 0) => None,
            (user, 0) => Some(tp!("shortcuts.summary.user_bindings", user)),
            (0, warnings) => Some(tp!("shortcuts.summary.problems", warnings)),
            (user, warnings) => Some(t!(
                "shortcuts.summary.both",
                bindings = tp!("shortcuts.summary.user_bindings", user),
                problems = tp!("shortcuts.summary.problems", warnings)
            )),
        }
    }
}

/// The name a group is listed under: where its keys work, in words. A view
/// added to the registry without a name here shows its registry name.
fn group_title(view: &'static str) -> SharedString {
    translated_group_title(view).unwrap_or(SharedString::new_static(view))
}

fn translated_group_title(view: &str) -> Option<SharedString> {
    Some(match view {
        "Workspace" => t!("shortcuts.group.workspace"),
        "Menu" => t!("shortcuts.group.menu"),
        "GraphView" => t!("shortcuts.group.graph"),
        "DiffViewer" => t!("shortcuts.group.diff"),
        "DetailPanel" => t!("shortcuts.group.detail"),
        "Sidebar" => t!("shortcuts.group.sidebar"),
        "BlameView" => t!("shortcuts.group.blame"),
        "FileHistoryView" => t!("shortcuts.group.file_history"),
        "ReflogView" => t!("shortcuts.group.reflog"),
        "InteractiveRebase" => t!("shortcuts.group.rebase"),
        "ThemeEditor" => t!("shortcuts.group.theme_editor"),
        "CreatePrDialog" => t!("shortcuts.group.create_pr"),
        "MarkdownText" => t!("shortcuts.group.markdown"),
        _ => return None,
    })
}

/// A command's short name: its command palette label without the category,
/// or for a panel command the palette does not offer, its entry in
/// [`panel_command_title`]. The full sentence from the registry stays on the
/// row's tooltip.
fn command_title(id: CommandId) -> SharedString {
    static PALETTE_LABELS: OnceLock<HashMap<CommandId, &'static str>> = OnceLock::new();
    let labels = PALETTE_LABELS.get_or_init(|| {
        crate::command_palette::palette_commands()
            .into_iter()
            .map(|command| (command.id, command.label))
            .collect()
    });
    let title = match labels.get(&id) {
        Some(label) => label.split_once(": ").map_or(*label, |(_, name)| name),
        None => panel_command_title(id).unwrap_or_else(|| id.description().trim_end_matches('.')),
    };
    SharedString::from(title)
}

/// Short names for the commands the palette does not list: panel keys,
/// selection movement and focus. Their registry descriptions are sentences
/// written for the tooltip ("Put Current followed by Incoming into the
/// selected conflict's Result."), too long to scan beside the palette's
/// two-word names. Each is read under its group's heading, so "Cursor down"
/// in the Diff group needs no "diff" in it. Kept here rather than in the
/// `commands!` registry because only this sheet shows them;
/// `every_bound_command_has_a_short_title` fails when a bound command is
/// added without one.
fn panel_command_title(id: CommandId) -> Option<&'static str> {
    use CommandId::*;
    Some(match id {
        CommandPalette => "Command Palette",
        NextTab => "Next Tab",
        PrevTab => "Previous Tab",
        CloseTab => "Close Tab",
        FocusSidebar => "Focus Sidebar",
        FocusGraph => "Focus Commit Graph",
        FocusDetailPanel => "Focus Details",
        FocusDiffViewer => "Focus Diff",
        FocusNextPanel => "Next Panel",
        FocusPrevPanel => "Previous Panel",
        ShrinkDetailPanel => "Narrow Details",
        GrowDetailPanel => "Widen Details",
        ShrinkDiffViewer => "Shorten Diff",
        GrowDiffViewer => "Heighten Diff",
        Cancel => "Dismiss",
        Confirm => "Activate / Submit",
        SelectNext => "Next Row",
        SelectPrev => "Previous Row",
        SelectFirst => "First Row",
        SelectLast => "Last Row",
        GraphSelectNext => "Next Commit",
        GraphSelectPrev => "Previous Commit",
        GraphSelectFirst => "Newest Commit",
        GraphSelectLast => "Oldest Commit",
        GraphExtendSelectionNext => "Extend Selection Down",
        GraphExtendSelectionPrev => "Extend Selection Up",
        SquashSelected => "Squash Selected",
        GraphCancel => "Close Search or Menu",
        CopyCommitSha => "Copy SHA",
        CopyCommitMessage => "Copy Message",
        DiffSelectNext => "Cursor Down",
        DiffSelectPrev => "Cursor Up",
        DiffSelectFirst => "First Line",
        DiffSelectLast => "Last Line",
        NextHunk => "Next Hunk",
        PrevHunk => "Previous Hunk",
        ToggleDiffDisplayMode => "Unified / Split",
        DiffToggleFileView => "Changes / Whole File",
        DiffTogglePreview => "Rendered / Source",
        DiffToggleImageZoom => "Image Fit / Actual Size",
        DiffShowBlame => "Blame File",
        DiffShowHistory => "File History",
        TogglePartialSelection => "Line Selection",
        StageSelection => "Stage Selection",
        UnstageSelection => "Unstage Selection",
        StageCurrentHunk => "Stage Hunk",
        UnstageCurrentHunk => "Unstage Hunk",
        ApplySelection => "Apply Selection",
        RevertSelection => "Revert Selection",
        ApplyFile => "Apply File",
        RevertFile => "Revert File",
        CopyDiffSelection => "Copy Lines",
        SelectAllDiffLines => "Select All Lines",
        ConflictUseCurrent => "Use Current",
        ConflictUseIncoming => "Use Incoming",
        ConflictUseBoth => "Use Both, Current First",
        ConflictUseBothReverse => "Use Both, Incoming First",
        ConflictReset => "Reset Conflict",
        ConflictSave => "Save and Stage",
        ConflictOpenEditor => "Open in Editor",
        ToggleFileTree => "Flat / Tree Layout",
        PrevCommitDetails => "Previous Commit",
        NextCommitDetails => "Next Commit",
        FileSearch => "Filter Files",
        ToggleStageRow => "Stage / Unstage",
        DiscardRow => "Discard or Delete",
        FilterBranches => "Filter Branches",
        BlameShowDiff => "Back to Diff",
        BlameShowHistory => "File History",
        HistoryShowDiff => "Back to Diff",
        HistoryShowBlame => "Blame File",
        RebaseMoveUp => "Move Up",
        RebaseMoveDown => "Move Down",
        RebasePick => "Pick",
        RebaseReword => "Reword",
        RebaseSquash => "Squash",
        RebaseFixup => "Fixup",
        RebaseDrop => "Drop",
        ReflogCopySha => "Copy SHA",
        ReflogCheckout => "Check Out",
        ReflogResetSoft => "Reset Here (soft)",
        ReflogResetHard => "Reset Here (hard)",
        ThemeEditorNextField => "Next Field",
        ThemeEditorPrevField => "Previous Field",
        SubmitPullRequest => "Create Pull Request",
        CopyText => "Copy Selection",
        SelectAllText => "Select All Text",
        _ => return None,
    })
}

/// Whether `entry` matches the filter `query`, already lower-cased: by its
/// name, its description, or a keystroke it is bound to.
fn matches_filter(entry: &CommandBindings, query: &str) -> bool {
    command_title(entry.command).to_lowercase().contains(query)
        || entry.command.description().to_lowercase().contains(query)
        || entry
            .bindings
            .iter()
            .any(|binding| binding.display.to_lowercase().contains(query))
}

/// The rows of `group` to show for `query`: every bound command when there is
/// no filter, and every matching command, bound or not, when there is one.
fn visible_rows<'a>(group: &'a CommandGroup, query: &str) -> Vec<&'a CommandBindings> {
    group
        .commands
        .iter()
        .filter(|entry| {
            if query.is_empty() {
                !entry.bindings.is_empty()
            } else {
                matches_filter(entry, query)
            }
        })
        .collect()
}

impl Render for ShortcutsHelp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("shortcuts-help").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.filter
                .update(cx, |filter, cx| filter.focus(window, cx));
        }

        let summary = keymap::summary(cx);
        let groups = summary.groups();
        let subtitle = Self::subtitle(&summary);
        let has_problems = summary.warning_count() > 0;
        let palette_hint = keymap::shortcut(CommandId::CommandPalette, cx);
        let keymap_file = keymap::keymap_path().display().to_string();
        let query = self.filter.read(cx).text().trim().to_lowercase();

        let shown: Vec<(&CommandGroup, Vec<&CommandBindings>)> = groups
            .iter()
            .map(|group| (group, visible_rows(group, &query)))
            .filter(|(_, rows)| !rows.is_empty())
            .collect();

        let colors = cx.colors().clone();
        let viewport = window.viewport_size();
        let viewport_width = f32::from(viewport.width);
        let viewport_height = f32::from(viewport.height);
        let modal_width = px((viewport_width - 32.0).clamp(300.0, 920.0));
        let modal_height = px((viewport_height - 32.0).clamp(280.0, 720.0));
        let use_two_columns = viewport_width >= 900.0;

        let body = if shown.is_empty() {
            div()
                .id("shortcuts-body")
                .flex_1()
                .min_h_0()
                .p_4()
                .child(
                    Label::new(t!(
                        "shortcuts.no_match",
                        query = self.filter.read(cx).text().trim().to_owned()
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .into_any_element()
        } else if use_two_columns {
            // Split the groups into two balanced columns by row count, so a
            // long block like the workspace's does not leave the second column
            // empty.
            let total: usize = shown.iter().map(|(_, rows)| rows.len()).sum();
            let mut running = 0usize;
            let split = shown
                .iter()
                .position(|(_, rows)| {
                    running += rows.len();
                    running * 2 >= total
                })
                .map_or(shown.len(), |index| index + 1)
                .min(shown.len());

            let mut left_col = div().v_flex().flex_1().min_w_0().gap_5();
            for (group, rows) in &shown[..split] {
                left_col = left_col.child(Self::render_group(group, rows, cx));
            }
            let mut right_col = div().v_flex().flex_1().min_w_0().gap_5();
            for (group, rows) in &shown[split..] {
                right_col = right_col.child(Self::render_group(group, rows, cx));
            }

            scrollable(
                "shortcuts-scroll",
                div()
                    .id("shortcuts-body")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_6()
                    .items_start()
                    .child(left_col)
                    .child(right_col),
            )
            .into_any_element()
        } else {
            let mut column = div().v_flex().w_full().gap_5();
            for (group, rows) in &shown {
                column = column.child(Self::render_group(group, rows, cx));
            }
            scrollable(
                "shortcuts-scroll",
                div()
                    .id("shortcuts-body")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_4()
                    .py_3()
                    .child(column),
            )
            .into_any_element()
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .w_full()
            .px_4()
            .py_2p5()
            .gap_3()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .v_flex()
                    .flex_none()
                    .child(
                        Label::new(t!("common.keyboard_shortcuts"))
                            .size(LabelSize::Default)
                            .weight(FontWeight::MEDIUM),
                    )
                    .when_some(subtitle, |title, subtitle| {
                        title.child(Label::new(subtitle).size(LabelSize::XSmall).color(
                            if has_problems {
                                Color::Warning
                            } else {
                                Color::Muted
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(320.))
                    .child(self.filter.clone()),
            )
            .child(div().flex_1())
            .child(
                Button::new("shortcuts-open-keymap", t!("common.edit_keymap"))
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .tooltip(SharedString::from(keymap_file))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.emit(ShortcutsHelpEvent::OpenKeymapFile);
                        this.dismiss(cx);
                    })),
            )
            .child(
                IconButton::new("shortcuts-close-btn", IconName::X)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("common.dismiss"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            );

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .w_full()
            .h(px(32.))
            .px_4()
            .justify_between()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                Label::new(t!("shortcuts.close_hint"))
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
            )
            .when_some(
                palette_hint.filter(|_| viewport_width >= 520.0),
                |footer, hint| {
                    footer.child(
                        Label::new(t!("shortcuts.more_actions", hint = hint))
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    )
                },
            );

        let modal = div()
            .id("shortcuts-help-container")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(el, "ShortcutsHelp", &["Menu"], cx, Self::dispatch_command)
            })
            .v_flex()
            .w(modal_width)
            .h(modal_height)
            .elevation_3(cx)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .child(footer)
            // The same entrance as every dialog (`rgitui_ui::Modal`).
            .enter_from("shortcuts-help-entrance", EnterFrom::Below);

        div()
            .id("shortcuts-help-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(crate::dialog_frame::backdrop(colors.background))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.dismiss(cx)),
            )
            .child(modal)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::conflict::BindingSpec;
    use crate::keymap::display::KeystrokeStyle;

    fn defaults() -> KeymapSummary {
        KeymapSummary::defaults(KeystrokeStyle::Words)
    }

    #[test]
    fn test_shortcuts_help_event_debug() {
        let event = ShortcutsHelpEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");
    }

    /// Every group the sheet renders has a readable name and at least one
    /// bound row, so no group renders as an empty heading.
    #[test]
    fn every_group_has_a_name_and_bound_rows() {
        let summary = defaults();
        for group in &summary.groups() {
            assert!(
                translated_group_title(group.view).is_some(),
                "{} has no human name",
                group.view
            );
            assert!(
                !visible_rows(group, "").is_empty(),
                "{} has no bound command",
                group.view
            );
        }
    }

    /// The longest short name allowed, so both columns of the sheet scan the
    /// same way and nothing wraps beside its key caps.
    const MAX_TITLE_CHARS: usize = 26;

    #[test]
    fn every_bound_command_has_a_short_title() {
        let summary = defaults();
        for entry in summary.commands() {
            if entry.bindings.is_empty() {
                continue;
            }
            let title = command_title(entry.command);
            assert!(
                title.chars().count() <= MAX_TITLE_CHARS,
                "{} has no short title (got \"{title}\")",
                entry.command
            );
        }
    }

    #[test]
    fn titles_are_short_names_not_sentences() {
        assert_eq!(command_title(CommandId::Fetch).as_ref(), "Fetch");
        assert_eq!(command_title(CommandId::StageAll).as_ref(), "Stage All");
        for meta in crate::keymap::registry::ALL_COMMANDS {
            let title = command_title(meta.id);
            assert!(!title.is_empty(), "{} has no title", meta.id);
            assert!(!title.ends_with('.'), "{title}");
        }
    }

    #[test]
    fn the_filter_finds_commands_by_name_description_and_key() {
        let summary = defaults();
        let workspace = summary
            .groups()
            .into_iter()
            .find(|group| group.view == "Workspace")
            .expect("a workspace group");

        let by_name = visible_rows(&workspace, "fetch");
        assert!(by_name
            .iter()
            .any(|entry| entry.command == CommandId::Fetch));

        let by_description = visible_rows(&workspace, "tracked remote");
        assert!(by_description
            .iter()
            .any(|entry| entry.command == CommandId::Fetch));

        let fetch_key = summary.display(CommandId::Fetch).expect("fetch is bound");
        let by_key = visible_rows(&workspace, &fetch_key.to_lowercase());
        assert!(by_key.iter().any(|entry| entry.command == CommandId::Fetch));
    }

    /// Unbound commands stay out of the way until the user searches, and are
    /// then found like any other.
    #[test]
    fn unbound_commands_appear_only_when_filtering() {
        let summary = defaults();
        let workspace = summary
            .groups()
            .into_iter()
            .find(|group| group.view == "Workspace")
            .expect("a workspace group");
        assert!(summary.display(CommandId::Push).is_none());

        assert!(!visible_rows(&workspace, "")
            .iter()
            .any(|entry| entry.command == CommandId::Push));
        assert!(visible_rows(&workspace, "push")
            .iter()
            .any(|entry| entry.command == CommandId::Push));
    }

    /// The old hand-written table advertised `Ctrl+Shift+F` for Fetch while the
    /// keymap bound `Ctrl+Shift+R`. The row now comes from the keymap, so the
    /// two cannot differ.
    #[test]
    fn a_row_shows_the_keystroke_the_keymap_binds() {
        let summary = defaults();
        assert_eq!(
            summary.display(CommandId::Fetch),
            crate::keymap::humanize_sequence(
                CommandId::Fetch.default_bindings()[0].0,
                KeystrokeStyle::Words
            )
        );
    }

    #[test]
    fn the_defaults_need_no_summary_line() {
        assert_eq!(ShortcutsHelp::subtitle(&defaults()), None);
    }

    /// A user binding and a conflict both have to be visible in the sheet: the
    /// tint comes from `is_user_defined`, the warning row from `warnings`.
    #[test]
    fn the_summary_and_rows_surface_user_bindings_and_conflicts() {
        let mut specs = crate::keymap::loader::default_specs();
        specs.push(BindingSpec::user_binding(
            "ctrl-alt-9",
            Some("Workspace"),
            "rgitui::Pull",
        ));
        specs.push(BindingSpec::user_binding(
            "ctrl-alt-9",
            Some("Workspace"),
            "rgitui::Push",
        ));
        let report = crate::keymap::conflict::detect_conflicts(&specs);
        let applied: Vec<usize> = (0..specs.len()).filter(|i| report.is_kept(*i)).collect();
        let summary = KeymapSummary::build(&specs, &applied, &report, KeystrokeStyle::Words);

        let subtitle = ShortcutsHelp::subtitle(&summary).expect("something to report");
        assert!(subtitle.contains("keymap.json"), "{subtitle}");
        assert!(subtitle.contains("problem"), "{subtitle}");

        // Push won, so it is tinted; Pull lost, so it carries the warning.
        assert!(summary.is_user_defined(CommandId::Push));
        assert_eq!(summary.warnings(CommandId::Pull).len(), 1);
        assert!(summary.warnings(CommandId::Pull)[0].contains("ignored"));
    }
}
