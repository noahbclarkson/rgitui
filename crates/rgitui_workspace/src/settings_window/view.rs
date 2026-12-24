//! The settings view rendered inside [`SettingsWindow`].
//!
//! Save semantics:
//! - Booleans, dropdowns, and other simple controls auto-commit to
//!   [`rgitui_settings::SettingsState`] and trigger an immediate
//!   `state.save()`.
//! - Text inputs commit ONLY on `TextInputEvent::Submit` (Enter). They
//!   update local state on `Changed(_)` for live display (e.g. masking)
//!   but never write through to settings on every keystroke. This avoids
//!   round-tripping OS-keychain secrets on every character. Closing the
//!   window with un-submitted text discards the change; the user must
//!   re-paste and Enter to persist.
//!
//! [`SettingsWindow`]: super::SettingsWindow

use gpui::prelude::*;
use gpui::{
    div, point, px, AnyElement, ClickEvent, Context, ElementId, Entity, EventEmitter, FontWeight,
    ScrollHandle, SharedString, Task, Window,
};
use rgitui_ai::catalog::{CatalogSource, ModelInfo};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::{
    config_dir, AiProvider, AutoFetchInterval, Compactness, GraphNodeStyle, GraphStyle,
    PullDiverged, PullLocalChanges, SettingsState,
};
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, Button, ButtonSize, ButtonStyle, CheckState, Checkbox, ConnectionState, Icon,
    IconButton, IconName, IconSize, Label, LabelSize, Picker, Scrollbar, TextInput, TextInputEvent,
};
use std::collections::{BTreeMap, BTreeSet};

use super::events::SettingsViewEvent;
use super::{SettingsWindowAction, SettingsWindowActionGlobal};
use crate::settings_problems::secret_error_text;
use crate::CommandId;

/// The commands the General section shows a keystroke for, each with the
/// message key of its description.
///
/// The keystroke comes from the keymap, so it cannot drift from what the keys
/// actually do. The description's English is the command's doc comment, which
/// `quick_reference_descriptions_match_the_command_doc_comments` keeps in step.
/// It is a short list on purpose; the full reference lives in the workspace's
/// shortcut panel.
const QUICK_REFERENCE_COMMANDS: &[(CommandId, &str)] = &[
    (CommandId::CommandPalette, key!("shortcuts.command_palette")),
    (CommandId::Search, key!("shortcuts.search")),
    (CommandId::StageAll, key!("shortcuts.stage_all")),
    (CommandId::UnstageAll, key!("shortcuts.unstage_all")),
    (CommandId::Commit, key!("shortcuts.commit")),
    (CommandId::OpenRepo, key!("shortcuts.open_repo")),
    (CommandId::Refresh, key!("shortcuts.refresh")),
    (CommandId::Settings, key!("shortcuts.settings")),
];

/// Where the AI page's tab order starts.
///
/// `tab_index` appeared zero times across this file, so roughly nine of ten
/// controls on the page were mouse-only even though `Button`, `Checkbox` and
/// `Disclosure` all already supported it.
pub(super) const SETTINGS_TAB_INDEX_BASE: isize = 100;

/// How many recent repositories can be kept.
const MIN_RECENT_REPOS: usize = 5;
const MAX_RECENT_REPOS: usize = 50;

const SETTINGS_SIDEBAR_WIDTH: f32 = 220.;

fn auto_fetch_options() -> Vec<rgitui_ui::SelectOption> {
    AutoFetchInterval::ALL
        .iter()
        .map(|interval| {
            let label = match interval.minutes() {
                0 => t!("settings.auto_fetch.off"),
                minutes => tp!("settings.auto_fetch.minutes", minutes),
            };
            rgitui_ui::SelectOption::new(interval.to_string(), label)
        })
        .collect()
}
const SETTINGS_CONTENT_PADDING: f32 = 28.;
const SETTINGS_CONTENT_WIDTH: f32 = 840.;
/// The page width from which theme names fit in two columns.
const THEME_COLUMNS_WIDTH: f32 = 480.;

/// Clean up a secret pasted from the clipboard, or say why it was refused.
///
/// Pure and testable. The old code took `text.lines().next()`, so a key that
/// arrived wrapped across lines was silently truncated while the UI reported a
/// successful import — and then failed with a 401 at request time.
pub(super) fn sanitize_pasted_secret(text: &str) -> Result<String, SharedString> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(t!("settings.secret.empty"));
    }
    if trimmed.lines().count() > 1 {
        return Err(t!("settings.secret.lines"));
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(t!("settings.secret.spaces"));
    }
    Ok(trimmed.to_string())
}

/// The last four characters of a secret, masked — `••••ZK7q`.
///
/// This is what makes "is this the right key?" answerable without unmasking
/// the whole thing.
pub(super) fn masked_tail(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("••••{tail}")
}

/// A coarse "2 min ago" for a verification timestamp.
pub(super) fn relative_age(elapsed: std::time::Duration) -> SharedString {
    let seconds = elapsed.as_secs();
    match seconds {
        0..=44 => t!("settings.age.just_now"),
        45..=5399 => t!("settings.age.minutes", count = (seconds + 30) / 60),
        5400..=86_399 => t!("settings.age.hours", count = (seconds + 1800) / 3600),
        _ => t!("settings.age.days", count = (seconds + 43_200) / 86_400),
    }
}

/// The option `delta` steps away from `selected`, or `None` when the move
/// would run off either end.
///
/// Clamps rather than wrapping: a radio group that jumps from the last option
/// back to the first makes it easy to overshoot a setting without noticing.
pub(super) fn adjacent_option<T: Clone + PartialEq>(
    options: &[T],
    selected: T,
    delta: isize,
) -> Option<T> {
    let current = options.iter().position(|option| *option == selected)?;
    let next = current as isize + delta;
    if next < 0 || next >= options.len() as isize {
        return None;
    }
    options.get(next as usize).cloned()
}

/// The name of the OS credential store, for the reassurance line under the key
/// field.
pub(super) fn credential_store_name() -> SharedString {
    #[cfg(target_os = "windows")]
    {
        t!("settings.ai.credential_store.windows")
    }
    #[cfg(target_os = "macos")]
    {
        t!("settings.ai.credential_store.macos")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        t!("settings.ai.credential_store.system_keyring")
    }
}

/// Which section of the settings is currently active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsSection {
    Theme,
    EditorDiff,
    Ai,
    Auth,
    General,
}

impl SettingsSection {
    /// The page's stable name, as stored in `settings_window_page` and used in
    /// element ids (a translated label would change with the language).
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Theme => "appearance",
            Self::EditorDiff => "editor",
            Self::Ai => "ai",
            Self::Auth => "auth",
            Self::General => "general",
        }
    }

    pub(super) fn from_id(id: &str) -> Option<Self> {
        [
            Self::Theme,
            Self::EditorDiff,
            Self::Ai,
            Self::Auth,
            Self::General,
        ]
        .into_iter()
        .find(|section| section.id() == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MaskedField {
    /// Each provider owns its own key field, so the variant carries which.
    AiApiKey(AiProvider),
}

/// A detected application available on the system.
#[derive(Debug, Clone)]
struct DetectedApp {
    display_name: String,
    command: String,
}

fn is_command_available(cmd: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        is_command_available_windows(cmd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new("which")
            .arg(cmd)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

#[cfg(target_os = "windows")]
fn is_command_available_windows(cmd: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let output = std::process::Command::new("cmd")
        .args(["/c", "where", cmd])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(out) => {
            let path_str = String::from_utf8_lossy(&out.stdout);
            for line in path_str.lines() {
                let line = line.trim();
                if !line.is_empty()
                    && !line.to_lowercase().ends_with(".bat")
                    && !line.to_lowercase().ends_with(".cmd")
                {
                    return true;
                }
            }
            false
        }
        Err(_) => false,
    }
}

fn detect_available_terminals() -> Vec<DetectedApp> {
    let candidates: &[(&str, &str)] = {
        #[cfg(target_os = "windows")]
        {
            &[
                ("Windows Terminal", "wt"),
                ("PowerShell", "pwsh"),
                ("PowerShell (Windows)", "powershell"),
                ("Command Prompt", "cmd"),
                ("Alacritty", "alacritty"),
                ("WezTerm", "wezterm"),
            ]
        }
        #[cfg(target_os = "macos")]
        {
            &[
                ("Alacritty", "alacritty"),
                ("WezTerm", "wezterm"),
                ("Kitty", "kitty"),
                ("iTerm", "iterm2"),
            ]
        }
        #[cfg(target_os = "linux")]
        {
            &[
                ("GNOME Terminal", "gnome-terminal"),
                ("Konsole", "konsole"),
                ("Alacritty", "alacritty"),
                ("WezTerm", "wezterm"),
                ("Kitty", "kitty"),
                ("Foot", "foot"),
                ("Xterm", "xterm"),
            ]
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            &[]
        }
    };

    let mut results = Vec::new();

    #[cfg(target_os = "macos")]
    {
        results.push(DetectedApp {
            display_name: "Terminal.app".to_string(),
            command: "Terminal.app".to_string(),
        });
    }

    for &(name, cmd) in candidates {
        if is_command_available(cmd) {
            results.push(DetectedApp {
                display_name: name.to_string(),
                command: cmd.to_string(),
            });
        }
    }
    results
}

fn detect_available_editors() -> Vec<DetectedApp> {
    let candidates: Vec<(&str, &str)> = {
        #[cfg(target_os = "windows")]
        {
            vec![
                ("VS Code", "code"),
                ("Cursor", "cursor"),
                ("Zed", "zed"),
                ("Sublime Text", "subl"),
                ("Neovim", "nvim"),
                ("Vim", "vim"),
                ("Nano", "nano"),
                ("Emacs", "emacs"),
                ("Notepad++", "notepad++"),
                ("Notepad", "notepad"),
            ]
        }
        #[cfg(not(target_os = "windows"))]
        {
            vec![
                ("VS Code", "code"),
                ("Cursor", "cursor"),
                ("Zed", "zed"),
                ("Sublime Text", "subl"),
                ("Neovim", "nvim"),
                ("Vim", "vim"),
                ("Nano", "nano"),
                ("Emacs", "emacs"),
            ]
        }
    };

    let mut results = Vec::new();
    for (name, cmd) in candidates {
        if is_command_available(cmd) {
            results.push(DetectedApp {
                display_name: name.to_string(),
                command: cmd.to_string(),
            });
        }
    }

    #[cfg(target_os = "macos")]
    {
        results.push(DetectedApp {
            display_name: "TextEdit".to_string(),
            command: "open -a TextEdit".to_string(),
        });
    }

    results
}

/// The settings view.
pub struct SettingsView {
    pub(super) active_section: SettingsSection,

    /// The Appearance page's controls.
    pub(super) appearance: super::appearance::AppearanceState,

    // AI state
    pub(super) ai_provider: AiProvider,
    pub(super) ai_model: String,
    pub(super) ai_commit_style: String,
    pub(super) ai_enabled: bool,
    pub(super) ai_inject_project_context: bool,
    pub(super) ai_use_tools: bool,
    pub(super) ai_openrouter_attribution: bool,
    /// The message language and custom instructions on the AI page.
    pub(super) ai_language_editor: Entity<TextInput>,
    pub(super) ai_instructions_editor: Entity<TextInput>,

    /// One key editor per provider. A single shared field is what let
    /// switching provider overwrite the previous provider's key.
    pub(super) ai_key_editors: BTreeMap<AiProvider, Entity<TextInput>>,
    /// The key text as loaded, so an unchanged field can skip the keychain
    /// write entirely — which is most of the cost of a save.
    pub(super) ai_keys_loaded: BTreeMap<AiProvider, String>,
    pub(super) ai_keys_unmasked: BTreeMap<AiProvider, bool>,
    /// Exactly one provider expands at a time, mirroring the Git page's
    /// accordion.
    pub(super) expanded_ai_provider: Option<AiProvider>,
    pub(super) ai_advanced_open: bool,
    pub(super) ai_base_url_editor: Entity<TextInput>,

    /// Result of the last connection test, per provider.
    pub(super) ai_connection: BTreeMap<AiProvider, ConnectionState>,
    pub(super) ai_connection_error: BTreeMap<AiProvider, String>,
    /// Why the key typed for a provider is not saved.
    pub(super) ai_key_save_error: BTreeMap<AiProvider, SharedString>,
    /// The running connection test per provider. A single slot dropped — and
    /// so cancelled — the test another row was still showing as in progress.
    pub(super) ai_test_tasks: BTreeMap<AiProvider, Task<()>>,
    /// Monotonic id for the next connection test.
    pub(super) ai_test_generation: u64,
    /// The in-flight test per provider, by that id. Editing the key or the
    /// base URL clears the entry, so a result that describes the credentials
    /// or the server the user just replaced is discarded rather than reported
    /// as verifying the new configuration.
    pub(super) ai_test_in_flight: BTreeMap<AiProvider, u64>,

    /// The live model catalogue, per provider, with where it came from.
    pub(super) ai_catalog: BTreeMap<AiProvider, Vec<ModelInfo>>,
    pub(super) ai_catalog_source: BTreeMap<AiProvider, CatalogSource>,
    pub(super) ai_catalog_error: BTreeMap<AiProvider, String>,
    /// Monotonic id for the next catalogue request. Drops superseded results,
    /// the same guard `apply_refresh_data` uses in `rgitui_git`.
    pub(super) ai_catalog_generation: u64,
    /// The in-flight request per provider, by that id; presence means the row
    /// is refreshing. One shared flag and one shared task slot meant expanding
    /// a second provider cancelled the first's fetch and then suppressed its
    /// own, leaving the newly opened row on its bundled list until the user
    /// pressed Refresh by hand.
    pub(super) ai_catalog_in_flight: BTreeMap<AiProvider, u64>,
    pub(super) ai_catalog_tasks: BTreeMap<AiProvider, Task<()>>,
    /// Providers whose cached catalogue no longer describes their credentials,
    /// so the next load must bypass the cache. `/models` results can be scoped
    /// to the key, and a cache written under the old one stays fresh for 24
    /// hours.
    pub(super) ai_catalog_stale: BTreeSet<AiProvider>,
    pub(super) ai_model_picker: Entity<Picker>,
    /// The provider whose model list is open. Per provider rather than a flag,
    /// so opening another provider's list does not have to make that provider
    /// the active one first.
    pub(super) ai_model_picker_provider: Option<AiProvider>,
    /// Debounces the keychain write so it happens once per pause in typing
    /// rather than once per keystroke.
    pub(super) pending_secret_save: Option<Task<()>>,

    /// The Accounts page's state.
    pub(super) accounts: super::accounts_section::AccountsState,

    /// The Editor & Diff page's controls.
    pub(super) diff_page: super::diff_section::DiffPageState,

    // General state
    /// Auto-fetch interval, chosen from a dropdown rather than a pill row.
    auto_fetch_select: Entity<rgitui_ui::Select>,
    max_recent_repos: usize,
    pub(super) compactness: Compactness,
    pub(super) font_size: u32,
    pub(super) graph_style: GraphStyle,
    pub(super) graph_node_style: GraphNodeStyle,
    pub(super) reduce_motion: bool,
    pub(super) show_subject_column: bool,
    auto_fetch_interval: AutoFetchInterval,
    pull_local_changes: PullLocalChanges,
    pull_diverged: PullDiverged,
    confirm_destructive_operations: bool,
    auto_check_updates: bool,
    watch_all_worktrees: bool,
    fetch_avatars: bool,
    load_third_party_images: bool,
    terminal_command_editor: Entity<TextInput>,
    editor_command_editor: Entity<TextInput>,
    detected_terminals: Vec<DetectedApp>,
    detected_editors: Vec<DetectedApp>,
    detection_complete: bool,
    selected_terminal_index: Option<usize>,
    selected_editor_index: Option<usize>,
    pub(super) feedback_message: Option<String>,
    pub(super) feedback_is_error: bool,
    /// Monotonic id for the current feedback message. An auto-clear timer
    /// captures the generation it was scheduled for and only clears the
    /// banner if it is still the active message, so a newer message is never
    /// dismissed by an older timer.
    feedback_generation: u64,

    /// Scroll position for the single scrollable content pane. Reset to the
    /// top whenever the user navigates to a different section so they always
    /// land on the section header rather than wherever a focused `TextInput`
    /// last triggered an auto-scroll-into-view.
    content_scroll: ScrollHandle,
}

impl EventEmitter<SettingsViewEvent> for SettingsView {}

impl SettingsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<SettingsState>().settings().clone();
        let appearance = super::appearance::AppearanceState::new(&settings, cx);

        // One editor per provider, each populated from that provider's own
        // keychain slot. Sharing a single field is what made a provider switch
        // destroy the previous provider's key and then assert "connected" for
        // one it had no credential for.
        let mut ai_key_editors = BTreeMap::new();
        let mut ai_keys_loaded = BTreeMap::new();
        for provider in AiProvider::ALL {
            let existing = cx
                .global::<SettingsState>()
                .ai_api_key_for(*provider)
                .unwrap_or_default();
            let placeholder = t!(
                "settings.ai.key.placeholder",
                provider = provider.display_name()
            );
            let editor = cx.new(|cx| {
                let mut input = TextInput::new(cx);
                input.set_placeholder(placeholder);
                input.set_masked(true);
                if !existing.is_empty() {
                    input.set_text(&existing, cx);
                }
                input
            });
            cx.subscribe(&editor, {
                let provider = *provider;
                move |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                    // Debounced rather than per-keystroke, so the OS keychain
                    // is not round-tripped for every character typed.
                    TextInputEvent::Changed(_) => {
                        this.invalidate_ai_provider(provider, cx);
                        this.schedule_secret_save(cx);
                    }
                    // Enter and blur both flush: typing a key and clicking away
                    // used to discard it silently, while pasting the same key
                    // saved it immediately.
                    TextInputEvent::Submit | TextInputEvent::Blurred => {
                        this.flush_secret_save(cx);
                        if let TextInputEvent::Submit = event {
                            this.test_ai_connection(provider, cx);
                        }
                    }
                }
            })
            .detach();
            ai_keys_loaded.insert(*provider, existing);
            ai_key_editors.insert(*provider, editor);
        }

        let ai_base_url_editor = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder("https://my-gateway.example.com/v1");
            input.set_text(settings.ai.endpoint_for(settings.ai.provider).base_url, cx);
            input
        });
        let (ai_language_editor, ai_instructions_editor) =
            Self::new_ai_message_editors(&settings.ai, cx);
        cx.subscribe(
            &ai_base_url_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                // The draft lives in the editor until Enter or blur, and only a
                // validated value is copied out. Mirroring every keystroke into
                // the field that `save_settings` writes meant a URL the UI had
                // just rejected still reached `settings.json` on the next
                // unrelated save — and then the provider's API key.
                if matches!(event, TextInputEvent::Submit | TextInputEvent::Blurred) {
                    this.commit_base_url_override(cx);
                }
            },
        )
        .detach();

        let auto_fetch_select = cx.new(|cx| {
            let mut select = rgitui_ui::Select::new("auto-fetch-select", cx);
            select.set_options(auto_fetch_options(), cx);
            select.set_selected(Some(settings.auto_fetch_interval.to_string().into()), cx);
            select
        });
        cx.subscribe(
            &auto_fetch_select,
            |this: &mut Self, _, event: &rgitui_ui::SelectEvent, cx| {
                if let rgitui_ui::SelectEvent::Changed(id) = event {
                    // An unparseable id can only mean the option list and this
                    // handler have drifted, so keep the current value rather
                    // than silently resetting the user's choice.
                    if let Ok(interval) = id.parse::<AutoFetchInterval>() {
                        this.auto_fetch_interval = interval;
                        this.save_settings(cx);
                    }
                }
            },
        )
        .detach();

        let ai_model_picker = cx.new(|cx| {
            let mut picker = Picker::new(cx);
            // A model newer than the catalogue, or one only a gateway serves,
            // has to be typed by hand.
            picker.set_allow_custom(true, cx);
            picker
        });
        cx.subscribe(
            &ai_model_picker,
            |this: &mut Self, _, event: &rgitui_ui::PickerEvent, cx| {
                let Some(provider) = this.ai_model_picker_provider else {
                    return;
                };
                match event {
                    rgitui_ui::PickerEvent::Selected(id) => {
                        this.select_ai_model(provider, id.to_string(), cx);
                    }
                    rgitui_ui::PickerEvent::Dismissed => {
                        this.ai_model_picker_provider = None;
                        cx.notify();
                    }
                    rgitui_ui::PickerEvent::RefreshRequested => {
                        this.refresh_ai_catalog(provider, true, cx);
                    }
                }
            },
        )
        .detach();

        let terminal_command_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("settings.custom_command.placeholder"));
            if !settings.terminal_command.is_empty() {
                ti.set_text(&settings.terminal_command, cx);
            }
            ti
        });

        let editor_command_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("settings.custom_command.placeholder"));
            if !settings.editor_command.is_empty() {
                ti.set_text(&settings.editor_command, cx);
            }
            ti
        });

        let detected_terminals = Vec::new();
        let detected_editors = Vec::new();
        let selected_terminal_index = None;
        let selected_editor_index = None;

        let terminal_cmd_for_detect = settings.terminal_command.clone();
        let editor_cmd_for_detect = settings.editor_command.clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let terminals = cx
                .background_executor()
                .spawn(async { detect_available_terminals() })
                .await;
            let editors = cx
                .background_executor()
                .spawn(async { detect_available_editors() })
                .await;
            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    this.detected_terminals = terminals;
                    this.detected_editors = editors;
                    this.detection_complete = true;
                    this.recompute_selected_indices(
                        &terminal_cmd_for_detect,
                        &editor_cmd_for_detect,
                    );
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();

        cx.subscribe(
            &terminal_command_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(text) => {
                    if text.is_empty() {
                        this.selected_terminal_index = if this.detected_terminals.is_empty() {
                            None
                        } else {
                            Some(0)
                        };
                    } else {
                        this.selected_terminal_index = this
                            .detected_terminals
                            .iter()
                            .position(|app| app.command == *text);
                    }
                }
                // Blur commits as well as Enter: the page autosaved every
                // checkbox but discarded typed text on close, so the same
                // value persisted or vanished depending on how it arrived.
                TextInputEvent::Submit | TextInputEvent::Blurred => {
                    this.save_settings(cx);
                }
            },
        )
        .detach();

        cx.subscribe(
            &editor_command_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(text) => {
                    if text.is_empty() {
                        this.selected_editor_index = if this.detected_editors.is_empty() {
                            None
                        } else {
                            Some(0)
                        };
                    } else {
                        this.selected_editor_index = this
                            .detected_editors
                            .iter()
                            .position(|app| app.command == *text);
                    }
                }
                // Blur commits as well as Enter: the page autosaved every
                // checkbox but discarded typed text on close, so the same
                // value persisted or vanished depending on how it arrived.
                TextInputEvent::Submit | TextInputEvent::Blurred => {
                    this.save_settings(cx);
                }
            },
        )
        .detach();

        // The graph's own Display menu writes these two straight to the
        // settings. This page saves every copy it holds, so its copies follow
        // or the next change made here would put the old values back.
        cx.observe_global::<SettingsState>(|this, cx| {
            let settings = cx.global::<SettingsState>().settings();
            let (node_style, subject_column) =
                (settings.graph_node_style, settings.show_subject_column);
            if this.graph_node_style != node_style || this.show_subject_column != subject_column {
                this.graph_node_style = node_style;
                this.show_subject_column = subject_column;
                cx.notify();
            }
        })
        .detach();

        // The picker keeps the notes it was handed, so it is rebuilt too.
        cx.observe_global::<rgitui_i18n::ActiveLanguage>(|this, cx| {
            this.translate_placeholders(cx);
            this.sync_model_picker(cx);
            this.auto_fetch_select.update(cx, |select, cx| {
                select.set_options(auto_fetch_options(), cx)
            });
        })
        .detach();

        Self {
            // Reopen on the page the user last had open.
            active_section: settings
                .settings_window_page
                .as_deref()
                .and_then(SettingsSection::from_id)
                .unwrap_or(SettingsSection::Theme),
            appearance,
            ai_provider: settings.ai.provider,
            ai_model: settings.ai.model.clone(),
            ai_commit_style: settings.ai.commit_style.clone(),
            ai_enabled: settings.ai.enabled,
            ai_inject_project_context: settings.ai.inject_project_context,
            ai_use_tools: settings.ai.use_tools,
            ai_openrouter_attribution: settings.ai.openrouter_attribution,
            ai_language_editor,
            ai_instructions_editor,
            ai_key_editors,
            ai_keys_loaded,
            ai_keys_unmasked: BTreeMap::new(),
            expanded_ai_provider: None,
            ai_advanced_open: false,
            ai_base_url_editor,
            ai_connection: BTreeMap::new(),
            ai_connection_error: BTreeMap::new(),
            ai_key_save_error: BTreeMap::new(),
            ai_test_tasks: BTreeMap::new(),
            ai_test_generation: 0,
            ai_test_in_flight: BTreeMap::new(),
            ai_catalog: BTreeMap::new(),
            ai_catalog_source: BTreeMap::new(),
            ai_catalog_error: BTreeMap::new(),
            ai_catalog_generation: 0,
            ai_catalog_in_flight: BTreeMap::new(),
            ai_catalog_tasks: BTreeMap::new(),
            ai_catalog_stale: BTreeSet::new(),
            ai_model_picker,
            ai_model_picker_provider: None,
            pending_secret_save: None,
            accounts: super::accounts_section::AccountsState::new(cx),
            diff_page: super::diff_section::DiffPageState::new(&settings, cx),
            max_recent_repos: settings.max_recent_repos,
            compactness: settings.compactness,
            font_size: settings.font_size,
            graph_style: settings.graph_style,
            graph_node_style: settings.graph_node_style,
            reduce_motion: settings.reduce_motion,
            show_subject_column: settings.show_subject_column,
            auto_fetch_interval: settings.auto_fetch_interval,
            auto_fetch_select,
            pull_local_changes: settings.pull_local_changes,
            pull_diverged: settings.pull_diverged,
            confirm_destructive_operations: settings.confirm_destructive_operations,
            auto_check_updates: settings.auto_check_updates,
            watch_all_worktrees: settings.watch_all_worktrees,
            fetch_avatars: settings.fetch_avatars,
            load_third_party_images: settings.load_third_party_images,
            terminal_command_editor,
            editor_command_editor,
            detected_terminals,
            detected_editors,
            detection_complete: false,
            selected_terminal_index,
            selected_editor_index,
            feedback_message: None,
            feedback_is_error: false,
            feedback_generation: 0,
            content_scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn reload_from_settings(&mut self, cx: &mut Context<Self>) {
        let mut ai_keys: BTreeMap<AiProvider, String> = BTreeMap::new();
        cx.read_global::<SettingsState, _>(|state, _cx| {
            let s = state.settings();
            self.ai_provider = s.ai.provider;
            self.ai_model = s.ai.model.clone();
            self.ai_commit_style = s.ai.commit_style.clone();
            self.ai_enabled = s.ai.enabled;
            self.ai_inject_project_context = s.ai.inject_project_context;
            self.ai_use_tools = s.ai.use_tools;
            self.ai_openrouter_attribution = s.ai.openrouter_attribution;
            for provider in AiProvider::ALL {
                ai_keys.insert(
                    *provider,
                    state.ai_api_key_for(*provider).unwrap_or_default(),
                );
            }
            self.expanded_ai_provider = None;
            self.ai_keys_unmasked.clear();
            self.max_recent_repos = s.max_recent_repos;
            self.compactness = s.compactness;
            self.font_size = s.font_size;
            self.graph_style = s.graph_style;
            self.graph_node_style = s.graph_node_style;
            self.reduce_motion = s.reduce_motion;
            self.show_subject_column = s.show_subject_column;
            self.auto_fetch_interval = s.auto_fetch_interval;
            self.pull_local_changes = s.pull_local_changes;
            self.pull_diverged = s.pull_diverged;
            self.confirm_destructive_operations = s.confirm_destructive_operations;
            self.auto_check_updates = s.auto_check_updates;
            self.watch_all_worktrees = s.watch_all_worktrees;
            self.fetch_avatars = s.fetch_avatars;
            self.load_third_party_images = s.load_third_party_images;
            self.feedback_generation = self.feedback_generation.wrapping_add(1);
            self.feedback_message = None;
            self.feedback_is_error = false;
        });
        self.reload_accounts(cx);

        let terminal_cmd = cx.read_global::<SettingsState, _>(|state, _cx| {
            state.settings().terminal_command.clone()
        });
        let editor_cmd = cx
            .read_global::<SettingsState, _>(|state, _cx| state.settings().editor_command.clone());
        self.terminal_command_editor
            .update(cx, |e, cx| e.set_text(&terminal_cmd, cx));
        self.editor_command_editor
            .update(cx, |e, cx| e.set_text(&editor_cmd, cx));

        self.recompute_selected_indices(&terminal_cmd, &editor_cmd);

        for (provider, key) in ai_keys {
            if let Some(editor) = self.ai_key_editors.get(&provider).cloned() {
                editor.update(cx, |e, cx| e.set_text(key.clone(), cx));
            }
            self.ai_keys_loaded.insert(provider, key);
        }
        self.reload_ai_message_editors(cx);
        let interval = self.auto_fetch_interval.to_string();
        self.auto_fetch_select.update(cx, |select, cx| {
            select.set_selected(Some(interval.into()), cx)
        });
        // A window reopened on the AI page shows it as navigating there does,
        // with a provider open; the accounts page does the same above.
        if self.active_section == SettingsSection::Ai {
            self.ai_page_opened(cx);
        }
    }

    fn recompute_selected_indices(&mut self, terminal_cmd: &str, editor_cmd: &str) {
        self.selected_terminal_index = if terminal_cmd.is_empty() {
            if self.detected_terminals.is_empty() {
                None
            } else {
                Some(0)
            }
        } else {
            self.detected_terminals
                .iter()
                .position(|app| app.command == terminal_cmd)
        };

        self.selected_editor_index = if editor_cmd.is_empty() {
            if self.detected_editors.is_empty() {
                None
            } else {
                Some(0)
            }
        } else {
            self.detected_editors
                .iter()
                .position(|app| app.command == editor_cmd)
        };
    }

    /// Switch the UI language. `selection` is `rgitui_i18n::SYSTEM_LANGUAGE` or
    /// a locale id. `set_language` refreshes every window, the workspace's
    /// included, so this only has to persist the choice.
    fn apply_language(&mut self, selection: String, cx: &mut Context<Self>) {
        rgitui_i18n::set_language(cx, &selection);
        cx.update_global::<SettingsState, _>(|state, _cx| {
            state.settings_mut().language = selection;
            if let Err(e) = state.save() {
                log::error!("Failed to save settings: {}", e);
            }
        });
    }

    /// Show a feedback message in the header banner. Informational and success
    /// messages auto-dismiss after a few seconds; errors stay until replaced or
    /// dismissed so the user has time to read them.
    pub(super) fn set_feedback(
        &mut self,
        message: impl Into<String>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        self.feedback_message = Some(message.into());
        self.feedback_is_error = is_error;

        if !is_error {
            let generation = self.feedback_generation;
            cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(5))
                    .await;
                this.update(cx, |this, cx| {
                    if this.feedback_generation == generation {
                        this.clear_feedback(cx);
                    }
                })
                .ok();
            })
            .detach();
        }

        cx.notify();
    }

    /// Clear the feedback banner.
    fn clear_feedback(&mut self, cx: &mut Context<Self>) {
        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        self.feedback_message = None;
        self.feedback_is_error = false;
        cx.notify();
    }

    /// Close the model list if it is open in front of the page, returning
    /// whether it was.
    ///
    /// Esc is bound to the settings window's Cancel, and gpui runs a binding
    /// before any key listener inside the page, so without this Esc would close
    /// the whole window rather than the list. (An open `Select` takes Esc
    /// before the bindings do.)
    pub(super) fn dismiss_open_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        self.dismiss_model_picker(cx)
    }

    /// Commit any text fields that have not yet been submitted via Enter and
    /// persist all settings. The standalone settings window invokes this on
    /// close so a pasted secret is not silently discarded.
    pub(super) fn commit_pending_edits(&mut self, cx: &mut Context<Self>) {
        self.commit_advanced(cx);
        if self.save_settings(cx) {
            self.set_feedback(t!("settings.saved_feedback").to_string(), false, cx);
        }
    }

    /// Persist all settings. Returns `true` when the save succeeded so callers
    /// can surface explicit confirmation.
    pub(super) fn save_settings(&mut self, cx: &mut Context<Self>) -> bool {
        // Collect only the keys whose editor text differs from what was
        // loaded. Skipping the unchanged ones removes almost the whole cost of
        // a save: every checkbox click used to issue a dozen synchronous
        // credential-store operations on the render thread.
        let changed_keys: Vec<(AiProvider, String)> = AiProvider::ALL
            .iter()
            .filter_map(|provider| {
                let editor = self.ai_key_editors.get(provider)?;
                let text = editor.read(cx).text().trim().to_string();
                let loaded = self.ai_keys_loaded.get(provider).map(String::as_str);
                (loaded != Some(text.as_str())).then_some((*provider, text))
            })
            .collect();
        let terminal_command = self.terminal_command_editor.read(cx).text().to_string();
        let editor_command = self.editor_command_editor.read(cx).text().to_string();

        let mut stored_keys = Vec::new();
        let mut refused_keys = Vec::new();
        let result = cx.update_global::<SettingsState, _>(|state, _cx| {
            // A key the keyring does not take holds up neither the other keys
            // nor the settings that have nothing to do with it.
            for (provider, key) in changed_keys {
                let secret = Some(key.as_str()).filter(|key| !key.is_empty());
                match state.set_ai_api_key_for(provider, secret) {
                    Ok(()) => stored_keys.push((provider, key)),
                    Err(error) => refused_keys.push((provider, error)),
                }
            }

            {
                let ai = &mut state.settings_mut().ai;
                ai.provider = self.ai_provider;
                ai.model = self.ai_model.clone();
                ai.models_by_provider
                    .insert(self.ai_provider.id().to_string(), self.ai_model.clone());
                ai.commit_style = self.ai_commit_style.clone();
                ai.enabled = self.ai_enabled;
                ai.inject_project_context = self.ai_inject_project_context;
                ai.use_tools = self.ai_use_tools;
                ai.openrouter_attribution = self.ai_openrouter_attribution;
                // `has_api_key` mirrors the active provider's flag, which
                // `set_ai_api_key_for` has already recorded from what the
                // keychain actually accepted.
                ai.has_api_key = ai.has_key_for(self.ai_provider);
            }
            state.set_max_recent_repos(self.max_recent_repos);
            state.settings_mut().compactness = self.compactness;
            state.settings_mut().font_size = self.font_size;
            state.settings_mut().graph_style = self.graph_style;
            state.settings_mut().graph_node_style = self.graph_node_style;
            state.settings_mut().reduce_motion = self.reduce_motion;
            state.settings_mut().show_subject_column = self.show_subject_column;
            state.settings_mut().auto_fetch_interval = self.auto_fetch_interval;
            state.settings_mut().pull_local_changes = self.pull_local_changes;
            state.settings_mut().pull_diverged = self.pull_diverged;
            state.settings_mut().confirm_destructive_operations =
                self.confirm_destructive_operations;
            state.settings_mut().auto_check_updates = self.auto_check_updates;
            state.settings_mut().watch_all_worktrees = self.watch_all_worktrees;
            state.settings_mut().fetch_avatars = self.fetch_avatars;
            state.settings_mut().load_third_party_images = self.load_third_party_images;
            state.settings_mut().terminal_command = terminal_command.trim().to_string();
            state.settings_mut().editor_command = editor_command.trim().to_string();
            state.save()
        });

        // Only a key the keychain accepted becomes the "loaded" baseline, so
        // one it refused is tried again with the next save.
        for (provider, key) in stored_keys {
            self.ai_key_save_error.remove(&provider);
            self.ai_keys_loaded.insert(provider, key);
        }
        let keys_stored = refused_keys.is_empty();
        for (provider, error) in refused_keys {
            log::error!("Failed to save the {} key: {error}", provider.id());
            self.ai_key_save_error
                .insert(provider, secret_error_text(&error));
        }

        let succeeded = match result {
            Ok(()) => {
                self.clear_feedback(cx);
                SettingsWindowActionGlobal::try_send(cx, SettingsWindowAction::SettingsChanged);
                keys_stored
            }
            Err(error) => {
                log::error!("Failed to save settings: {}", error);
                self.set_feedback(error.to_string(), true, cx);
                false
            }
        };
        cx.notify();
        succeeded
    }

    pub(super) fn is_field_unmasked(&self, field: MaskedField) -> bool {
        match field {
            MaskedField::AiApiKey(provider) => self
                .ai_keys_unmasked
                .get(&provider)
                .copied()
                .unwrap_or(false),
        }
    }

    pub(super) fn toggle_mask_visibility(&mut self, field: MaskedField, cx: &mut Context<Self>) {
        match field {
            MaskedField::AiApiKey(provider) => {
                let unmasked = !self.is_field_unmasked(field);
                self.ai_keys_unmasked.insert(provider, unmasked);
                if let Some(editor) = self.ai_key_editors.get(&provider).cloned() {
                    editor.update(cx, |e, _cx| e.set_masked(!unmasked));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn import_from_clipboard(&mut self, field: MaskedField, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            self.set_feedback(t!("settings.secret.empty"), true, cx);
            return;
        };

        let Some(text) = clipboard.text() else {
            self.set_feedback(t!("settings.secret.empty"), true, cx);
            return;
        };

        // A multi-line paste used to be silently truncated to its first line
        // while reporting success, so a wrapped key looked accepted and then
        // 401'd at request time.
        let imported = match sanitize_pasted_secret(&text) {
            Ok(secret) => secret,
            Err(message) => {
                self.set_feedback(message, true, cx);
                return;
            }
        };
        match field {
            MaskedField::AiApiKey(provider) => {
                if let Some(editor) = self.ai_key_editors.get(&provider).cloned() {
                    editor.update(cx, |e, cx| e.set_text(&imported, cx));
                }
            }
        }

        self.feedback_generation = self.feedback_generation.wrapping_add(1);
        self.feedback_message = Some(t!("settings.secret.imported").to_string());
        self.feedback_is_error = false;
        self.save_settings(cx);
    }

    // ── Helper: section header with icon ────────────────────────────────
    // ── Helper: setting group card ──────────────────────────────────────
    pub(super) fn setting_card(cx: &Context<Self>) -> gpui::Div {
        let colors = cx.colors().clone();
        div()
            .v_flex()
            .w_full()
            .min_w_0()
            // Clip at the card, so the next overflow reads as a card bug
            // rather than escaping to be sliced at the window edge.
            .overflow_hidden()
            .p(px(16.))
            .gap(px(12.))
            .rounded_large()
            .bg(colors.surface_background)
            .border_1()
            .border_color(colors.border_variant)
    }

    pub(super) fn section_divider(cx: &Context<Self>) -> gpui::Div {
        let colors = cx.colors().clone();
        div().w_full().h(px(1.)).bg(colors.border_variant)
    }

    // ── Helper: setting row label ───────────────────────────────────────
    pub(super) fn setting_label(
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
    ) -> impl IntoElement {
        div()
            .v_flex()
            .gap(px(2.))
            .child(Label::new(title).title())
            .child(Label::new(description).caption().color(Color::Muted))
    }

    /// One setting: its name and what it does on the left, its control on the
    /// right, or under the text when the page is too narrow for both.
    pub(super) fn setting_row(
        title: impl Into<SharedString>,
        description: Option<SharedString>,
        control: impl IntoElement,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .w_full()
            .min_w_0()
            .gap_x(px(16.))
            .gap_y(px(8.))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w(rems_from_px(240.))
                    .gap(px(2.))
                    .child(Label::new(title).body().weight(FontWeight::MEDIUM))
                    .when_some(description, |el, description| {
                        el.child(Label::new(description).caption().color(Color::Muted))
                    }),
            )
            .child(div().flex_shrink_0().max_w_full().child(control))
    }

    /// A setting that is on or off. The whole row toggles it.
    pub(super) fn toggle_row(
        id: &'static str,
        title: impl Into<SharedString>,
        description: Option<SharedString>,
        checked: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_toggle = std::rc::Rc::new(on_toggle);
        let toggle = on_toggle.clone();
        let checkbox = Checkbox::new(
            id,
            if checked {
                CheckState::Checked
            } else {
                CheckState::Unchecked
            },
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            toggle(this, cx);
        }));
        Self::setting_row(title, description, checkbox)
            .id(SharedString::from(format!("{id}-row")))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| on_toggle(this, cx)))
    }

    /// `-`, the value, `+`. `on_step` gets -1 or 1; a button whose end of the
    /// range is reached is disabled.
    pub(super) fn stepper(
        id: &'static str,
        value: impl Into<SharedString>,
        (at_min, at_max): (bool, bool),
        on_step: impl Fn(&mut Self, i32, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors().clone();
        let on_step = std::rc::Rc::new(on_step);
        let button = |suffix: &str, icon: IconName, step: i32, disabled: bool| {
            let on_step = on_step.clone();
            IconButton::new(SharedString::from(format!("{id}-{suffix}")), icon)
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| on_step(this, step, cx)))
        };
        let down = button("dec", IconName::Minus, -1, at_min);
        let up = button("inc", IconName::Plus, 1, at_max);
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(down)
            .child(
                div()
                    .min_w(rems_from_px(40.))
                    .px(px(6.))
                    .h(rems_from_px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(colors.editor_background)
                    .border_1()
                    .border_color(colors.border)
                    .rounded_small()
                    .child(Label::new(value).body()),
            )
            .child(up)
    }

    /// Has `group`, which holds one element for each of `options`, choose
    /// between them from the keyboard.
    ///
    /// The container is a single tab stop and the arrow keys move within it,
    /// which is the radio-group convention — putting every option in the tab
    /// order would make a four-option row cost four tabs to skip. It gets a
    /// border, which shows while the keyboard is on it.
    pub(super) fn radio_group<T: Clone + PartialEq + 'static>(
        group: gpui::Stateful<gpui::Div>,
        options: Vec<T>,
        selected: T,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let focused = cx.colors().border_focused;
        group
            .tab_index(0)
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style: gpui::StyleRefinement| style.border_color(focused))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                let delta: isize = match event.keystroke.key.as_str() {
                    "left" | "up" => -1,
                    "right" | "down" => 1,
                    _ => return,
                };
                let next = if options.contains(&selected) {
                    adjacent_option(&options, selected.clone(), delta)
                } else {
                    options.first().cloned()
                };
                let Some(next) = next else {
                    return;
                };
                cx.stop_propagation();
                on_select(this, next, cx);
            }))
    }

    // ── Helper: pill toggle group ───────────────────────────────────────
    /// A row of mutually exclusive pills. Each option pairs the value it
    /// selects with the label it shows, so the label can be translated without
    /// the selection depending on its text.
    pub(super) fn pill_group<T: Copy + PartialEq + 'static>(
        &self,
        group_id: &str,
        options: &[(T, SharedString)],
        selected: T,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_select = std::rc::Rc::new(on_select);
        let colors = cx.colors().clone();

        // `flex_wrap()`, and `div().flex().flex_row()` rather than `h_flex()`.
        //
        // Flex children default to `min-width: auto`, so a `Label` cannot
        // shrink below its min-content width: without wrapping, this row grew
        // past its card and was finally sliced at the window edge. The default
        // window could not render the default provider's own model list.
        // `h_flex()` is `flex_row().items_center()`, and once a row wraps that
        // forced centring breaks the moment any pill grows a second line.
        let keyboard_options: Vec<T> = options.iter().map(|(value, _)| *value).collect();
        let keyboard_select = on_select.clone();

        let row = div()
            .id(ElementId::Name(SharedString::from(format!(
                "pill-group-{group_id}"
            ))))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_start()
            .gap(px(4.))
            .p(px(3.))
            .rounded_medium()
            .bg(colors.element_background);
        let mut row = Self::radio_group(
            row,
            keyboard_options,
            selected,
            move |this, value, cx| keyboard_select(this, value, cx),
            cx,
        );

        for (idx, (value, label)) in options.iter().cloned().enumerate() {
            let is_selected = value == selected;
            let on_select = on_select.clone();

            row = row.child(
                div()
                    .id(ElementId::NamedInteger(
                        SharedString::from(format!("pill-{}", group_id)),
                        idx as u64,
                    ))
                    .h_flex()
                    .h(rems_from_px(28.))
                    .px(px(12.))
                    .items_center()
                    .justify_center()
                    .rounded_small()
                    .cursor_pointer()
                    .when(is_selected, |el| {
                        el.bg(colors.elevated_surface_background)
                            .border_1()
                            .border_color(colors.border)
                    })
                    .when(!is_selected, |el| {
                        el.hover(|s| s.bg(colors.ghost_element_hover))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        on_select(this, value, cx);
                    }))
                    .child(
                        Label::new(label)
                            .size(LabelSize::XSmall)
                            .color(if is_selected {
                                Color::Default
                            } else {
                                Color::Muted
                            })
                            .weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            }),
                    ),
            );
        }

        row
    }

    // ── Sidebar navigation ──────────────────────────────────────────────
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();

        // The element id is derived from the section, not the label: a
        // localized label would give the same nav item a different id per
        // language and reset its interaction state on a language switch.
        let sections: [(SettingsSection, IconName, SharedString); 5] = [
            (
                SettingsSection::Theme,
                IconName::Eye,
                t!("settings.nav.appearance"),
            ),
            (
                SettingsSection::EditorDiff,
                IconName::Edit,
                t!("settings.nav.editor"),
            ),
            (
                SettingsSection::Ai,
                IconName::Sparkle,
                t!("settings.nav.ai"),
            ),
            (
                SettingsSection::Auth,
                IconName::User,
                t!("settings.nav.accounts"),
            ),
            (
                SettingsSection::General,
                IconName::Settings,
                t!("settings.nav.general"),
            ),
        ];

        let mut sidebar = div()
            .id("settings-sidebar")
            .v_flex()
            .w(rems_from_px(SETTINGS_SIDEBAR_WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(colors.surface_background)
            .border_r_1()
            .border_color(colors.border_variant)
            .pt(px(12.))
            .pb(px(12.))
            .gap(px(2.))
            .px(px(8.));

        // Header
        sidebar = sidebar.child(
            div()
                .h_flex()
                .gap(px(8.))
                .items_center()
                .px(px(8.))
                .pb(px(12.))
                .child(
                    Icon::new(IconName::Settings)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(t!("settings.nav.preferences"))
                        .size(LabelSize::Small)
                        .weight(FontWeight::BOLD)
                        .color(Color::Muted),
                ),
        );

        for (index, (section, icon, label_str)) in sections.into_iter().enumerate() {
            let id = section.id();
            let is_active = section == self.active_section;

            sidebar = sidebar.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "settings-nav-{}",
                        id
                    ))))
                    .h_flex()
                    .w_full()
                    .h(rems_from_px(36.))
                    .px(px(10.))
                    .gap(px(8.))
                    .items_center()
                    .rounded_medium()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .cursor_pointer()
                    // The nav comes before the page body in the tab order, so
                    // Tab from the top reaches the sections first.
                    .tab_index(index as isize + 1)
                    .focus_visible({
                        let focused = colors.border_focused;
                        move |style: gpui::StyleRefinement| style.border_color(focused)
                    })
                    .when(is_active, |el| el.bg(colors.ghost_element_selected))
                    .when(!is_active, |el| {
                        el.hover(|s| s.bg(colors.ghost_element_hover))
                            .active(|s| s.bg(colors.ghost_element_active))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.active_section = section;
                        if section == SettingsSection::Ai {
                            this.ai_page_opened(cx);
                        }
                        if section == SettingsSection::Auth {
                            this.on_accounts_shown(cx);
                        }
                        cx.update_global::<SettingsState, _>(|state, _| {
                            state.settings_mut().settings_window_page =
                                Some(section.id().to_string());
                            if let Err(error) = state.save() {
                                log::warn!("settings: could not remember the open page: {error}");
                            }
                        });
                        // Always land at the top of the new section: a focused
                        // TextInput further down can otherwise trigger an
                        // auto-scroll-into-view and dump the user mid-content.
                        this.content_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }))
                    .child(Icon::new(icon).size(IconSize::Small).color(if is_active {
                        Color::Accent
                    } else {
                        Color::Muted
                    }))
                    .child(
                        Label::new(label_str)
                            .size(LabelSize::Small)
                            .weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .color(if is_active {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                    ),
            );
        }

        sidebar
    }

    // ── Theme section ───────────────────────────────────────────────────
    /// Language picker. Lists "Match system language" plus every locale
    /// `rgitui_i18n` found, labelled in its own language so a user who cannot
    /// read the current UI language can still find theirs.
    pub(super) fn render_language_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = Self::setting_card(cx);
        card = card.child(Self::setting_label(
            t!("settings.language.label"),
            t!("settings.language.description"),
        ));

        let system_detail = match (
            rgitui_i18n::system_locale_match(),
            rgitui_i18n::system_locale_id(),
        ) {
            (Some(locale), _) => {
                t!(
                    "settings.language.system_detail",
                    language = locale.native_name
                )
            }
            (None, Some(id)) => t!("settings.language.system_untranslated", language = id),
            (None, None) => t!("settings.language.system_unknown"),
        };
        let selected = rgitui_i18n::language_selection();

        let mut selections = vec![rgitui_i18n::SYSTEM_LANGUAGE.to_string()];
        selections.extend(
            rgitui_i18n::available_locales()
                .iter()
                .map(|locale| locale.id.to_string()),
        );
        let options = div()
            .id("language-options")
            .v_flex()
            .w_full()
            .gap(px(6.))
            .p(px(2.))
            .rounded_medium();
        let mut options = Self::radio_group(
            options,
            selections,
            selected.to_string(),
            Self::apply_language,
            cx,
        );
        options = options.child(self.language_option(
            0,
            rgitui_i18n::SYSTEM_LANGUAGE,
            &selected,
            t!("settings.language.system"),
            system_detail,
            cx,
        ));

        for (idx, locale) in rgitui_i18n::available_locales().iter().enumerate() {
            let missing = rgitui_i18n::missing_count_of(&locale.id);
            let detail = if missing == 0 {
                t!("settings.language.complete")
            } else {
                tp!("settings.language.missing", missing)
            };

            options = options.child(self.language_option(
                idx as u64 + 1,
                &locale.id,
                &selected,
                SharedString::from(locale.native_name.clone()),
                detail,
                cx,
            ));
        }

        card.child(options)
    }

    /// One row of the language picker.
    fn language_option(
        &self,
        index: u64,
        selection: &str,
        selected: &str,
        title: SharedString,
        detail: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();
        let is_selected = selected == selection;
        let selection = selection.to_string();

        div()
            .id(ElementId::NamedInteger("language-option".into(), index))
            .h_flex()
            .w_full()
            .px(px(12.))
            .py(px(8.))
            .gap(px(10.))
            .items_center()
            .rounded_medium()
            .cursor_pointer()
            .when(is_selected, |el| {
                el.bg(colors.ghost_element_selected)
                    .border_1()
                    .border_color(colors.border_focused)
            })
            .when(!is_selected, |el| {
                el.border_1()
                    .border_color(colors.border_variant)
                    .hover(|s| s.bg(colors.ghost_element_hover))
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.apply_language(selection.clone(), cx);
            }))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            }),
                    )
                    .child(
                        Label::new(detail)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .when(is_selected, |el| {
                el.child(
                    Icon::new(IconName::Check)
                        .size(IconSize::Small)
                        .color(Color::Accent),
                )
            })
    }

    // ── Git section ──────────────────────────────────────────────────────
    // ── General section ─────────────────────────────────────────────────
    fn render_general_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();

        let mut section = div().v_flex().w_full().gap(px(16.));

        section = section.child(
            Self::setting_card(cx)
                .child(Self::setting_row(
                    t!("settings.max_recent.title"),
                    None,
                    Self::stepper(
                        "max-repos",
                        self.max_recent_repos.to_string(),
                        (
                            self.max_recent_repos <= MIN_RECENT_REPOS,
                            self.max_recent_repos >= MAX_RECENT_REPOS,
                        ),
                        |this, step, cx| {
                            this.max_recent_repos = this
                                .max_recent_repos
                                .saturating_add_signed(step as isize * 5)
                                .clamp(MIN_RECENT_REPOS, MAX_RECENT_REPOS);
                            this.save_settings(cx);
                        },
                        cx,
                    ),
                ))
                .child(Self::section_divider(cx))
                .child(Self::setting_row(
                    t!("settings.auto_fetch.title"),
                    Some(t!("settings.auto_fetch.description")),
                    // A `Select`, not a pill row: the widest closed choice on
                    // the page, with nothing to compare side by side.
                    div()
                        .w(rems_from_px(200.))
                        .child(self.auto_fetch_select.clone()),
                )),
        );

        section = section.child(
            Self::setting_card(cx)
                .child(Self::setting_row(
                    t!("settings.pull_local_changes.title"),
                    Some(t!("settings.pull_local_changes.description")),
                    self.pill_group(
                        "pull-local-changes",
                        &[
                            (
                                PullLocalChanges::GitDecides,
                                t!("settings.pull_local_changes.git_decides"),
                            ),
                            (
                                PullLocalChanges::Autostash,
                                t!("settings.pull_local_changes.autostash"),
                            ),
                            (
                                PullLocalChanges::RequireClean,
                                t!("settings.pull_local_changes.require_clean"),
                            ),
                        ],
                        self.pull_local_changes,
                        |this, value, cx| {
                            this.pull_local_changes = value;
                            this.save_settings(cx);
                        },
                        cx,
                    ),
                ))
                .child(Self::section_divider(cx))
                .child(Self::setting_row(
                    t!("settings.pull_diverged.title"),
                    Some(t!("settings.pull_diverged.description")),
                    self.pill_group(
                        "pull-diverged",
                        &[
                            (
                                PullDiverged::GitConfig,
                                t!("settings.pull_diverged.git_config"),
                            ),
                            (PullDiverged::Merge, t!("settings.pull_diverged.merge")),
                            (PullDiverged::Rebase, t!("settings.pull_diverged.rebase")),
                        ],
                        self.pull_diverged,
                        |this, value, cx| {
                            this.pull_diverged = value;
                            this.save_settings(cx);
                        },
                        cx,
                    ),
                )),
        );

        section = section.child(
            Self::setting_card(cx)
                .child(Self::toggle_row(
                    "confirm-destructive-toggle",
                    t!("settings.confirm_destructive.title"),
                    Some(t!("settings.confirm_destructive.description")),
                    self.confirm_destructive_operations,
                    |this, cx| {
                        this.confirm_destructive_operations = !this.confirm_destructive_operations;
                        this.save_settings(cx);
                    },
                    cx,
                ))
                .child(Self::section_divider(cx))
                .child(Self::toggle_row(
                    "auto-check-updates-toggle",
                    t!("settings.check_updates.title"),
                    Some(t!("settings.check_updates.description")),
                    self.auto_check_updates,
                    |this, cx| {
                        this.auto_check_updates = !this.auto_check_updates;
                        this.save_settings(cx);
                    },
                    cx,
                ))
                .child(Self::section_divider(cx))
                .child(Self::toggle_row(
                    "watch-all-worktrees-toggle",
                    t!("settings.watch_worktrees.title"),
                    Some(t!("settings.watch_worktrees.description")),
                    self.watch_all_worktrees,
                    |this, cx| {
                        this.watch_all_worktrees = !this.watch_all_worktrees;
                        this.save_settings(cx);
                    },
                    cx,
                )),
        );
        section = section.child(
            Self::setting_card(cx)
                .child(Self::toggle_row(
                    "fetch-avatars-toggle",
                    t!("settings.fetch_avatars.title"),
                    Some(t!("settings.fetch_avatars.description")),
                    self.fetch_avatars,
                    |this, cx| {
                        this.fetch_avatars = !this.fetch_avatars;
                        this.save_settings(cx);
                    },
                    cx,
                ))
                .child(Self::section_divider(cx))
                .child(Self::toggle_row(
                    "third-party-images-toggle",
                    t!("settings.load_third_party_images.title"),
                    Some(t!("settings.load_third_party_images.description")),
                    self.load_third_party_images,
                    |this, cx| {
                        this.load_third_party_images = !this.load_third_party_images;
                        this.save_settings(cx);
                    },
                    cx,
                )),
        );

        // External tools card
        let mut tools_card = Self::setting_card(cx);
        let terminal_custom_text = self.terminal_command_editor.read(cx).text().to_string();
        let editor_custom_text = self.editor_command_editor.read(cx).text().to_string();
        let terminal_has_custom = !terminal_custom_text.is_empty()
            && !self
                .detected_terminals
                .iter()
                .any(|app| app.command == terminal_custom_text);
        let editor_has_custom = !editor_custom_text.is_empty()
            && !self
                .detected_editors
                .iter()
                .any(|app| app.command == editor_custom_text);

        let mut terminal_section = div().v_flex().gap(px(6.)).child(
            Label::new(t!("settings.terminal"))
                .size(LabelSize::XSmall)
                .weight(FontWeight::SEMIBOLD),
        );

        if self.detected_terminals.is_empty() {
            let msg = if self.detection_complete {
                t!("settings.terminal.none")
            } else {
                t!("settings.terminal.detecting")
            };
            terminal_section =
                terminal_section.child(Label::new(msg).size(LabelSize::XSmall).color(Color::Muted));
        } else {
            let mut list = div()
                .id("detected-terminals-list")
                .v_flex()
                .gap(px(2.))
                .p(px(4.))
                .max_h(px(180.))
                .rounded_medium()
                .bg(colors.element_background);

            for (i, app) in self.detected_terminals.iter().enumerate() {
                let is_selected = self.selected_terminal_index == Some(i) && !terminal_has_custom;
                let display = SharedString::from(format!("{} ({})", app.display_name, app.command));
                let hover_bg = colors.ghost_element_hover;
                let selected_bg = colors.elevated_surface_background;
                let border_color = colors.border;
                let accent = colors.text_accent;

                let mut row = div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "terminal-{}",
                        i
                    ))))
                    .h_flex()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(4.))
                    .items_center()
                    .rounded_medium()
                    .cursor_pointer();

                if is_selected {
                    row = row.bg(selected_bg).border_1().border_color(border_color);
                } else {
                    row = row.hover(move |s| s.bg(hover_bg));
                }

                let dot = div().w(px(8.)).h(px(8.)).rounded_full().flex_shrink_0();
                let dot = if is_selected {
                    dot.bg(accent)
                } else {
                    dot.border_1().border_color(border_color)
                };

                let label_color = if is_selected {
                    Color::Default
                } else {
                    Color::Muted
                };

                row = row.child(dot).child(
                    Label::new(display)
                        .size(LabelSize::XSmall)
                        .color(label_color),
                );

                row = row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.selected_terminal_index = Some(i);
                    if let Some(app) = this.detected_terminals.get(i) {
                        this.terminal_command_editor
                            .update(cx, |e, cx| e.set_text(&app.command, cx));
                    }
                    this.save_settings(cx);
                }));

                list = list.child(row);
            }
            terminal_section =
                terminal_section.child(scrollable("detected-terminals-scroll", list));
        }

        terminal_section = terminal_section.child(
            div()
                .v_flex()
                .gap(px(2.))
                .child(
                    Label::new(t!("settings.custom_command"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(self.terminal_command_editor.clone()),
        );

        let mut editor_section = div().v_flex().gap(px(6.)).child(
            Label::new(t!("settings.editor"))
                .size(LabelSize::XSmall)
                .weight(FontWeight::SEMIBOLD),
        );

        if self.detected_editors.is_empty() {
            let msg = if self.detection_complete {
                t!("settings.editor.none")
            } else {
                t!("settings.editor.detecting")
            };
            editor_section =
                editor_section.child(Label::new(msg).size(LabelSize::XSmall).color(Color::Muted));
        } else {
            let mut list = div()
                .id("detected-editors-list")
                .v_flex()
                .gap(px(2.))
                .p(px(4.))
                .max_h(px(180.))
                .rounded_medium()
                .bg(colors.element_background);

            for (i, app) in self.detected_editors.iter().enumerate() {
                let is_selected = self.selected_editor_index == Some(i) && !editor_has_custom;
                let display = SharedString::from(format!("{} ({})", app.display_name, app.command));
                let hover_bg = colors.ghost_element_hover;
                let selected_bg = colors.elevated_surface_background;
                let border_color = colors.border;
                let accent = colors.text_accent;

                let mut row = div()
                    .id(ElementId::Name(SharedString::from(format!("editor-{}", i))))
                    .h_flex()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(4.))
                    .items_center()
                    .rounded_medium()
                    .cursor_pointer();

                if is_selected {
                    row = row.bg(selected_bg).border_1().border_color(border_color);
                } else {
                    row = row.hover(move |s| s.bg(hover_bg));
                }

                let dot = div().w(px(8.)).h(px(8.)).rounded_full().flex_shrink_0();
                let dot = if is_selected {
                    dot.bg(accent)
                } else {
                    dot.border_1().border_color(border_color)
                };

                let label_color = if is_selected {
                    Color::Default
                } else {
                    Color::Muted
                };

                row = row.child(dot).child(
                    Label::new(display)
                        .size(LabelSize::XSmall)
                        .color(label_color),
                );

                row = row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.selected_editor_index = Some(i);
                    if let Some(app) = this.detected_editors.get(i) {
                        this.editor_command_editor
                            .update(cx, |e, cx| e.set_text(&app.command, cx));
                    }
                    this.save_settings(cx);
                }));

                list = list.child(row);
            }
            editor_section = editor_section.child(scrollable("detected-editors-scroll", list));
        }

        editor_section = editor_section.child(
            div()
                .v_flex()
                .gap(px(2.))
                .child(
                    Label::new(t!("settings.custom_command"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(self.editor_command_editor.clone()),
        );

        tools_card = tools_card.child(
            div()
                .v_flex()
                .gap(px(16.))
                .child(Self::setting_label(
                    t!("settings.external_tools.title"),
                    t!("settings.external_tools.description"),
                ))
                .child(terminal_section)
                .child(editor_section),
        );
        section = section.child(tools_card);

        // Keyboard shortcuts quick reference, read from the keymap in force so
        // it follows the user's keymap.json instead of quoting a default.
        let mut shortcuts_card = Self::setting_card(cx);
        let mut shortcuts_list = div().v_flex().gap(px(8.)).child(Self::setting_label(
            t!("common.keyboard_shortcuts"),
            t!("settings.shortcuts.description"),
        ));
        for (id, description) in QUICK_REFERENCE_COMMANDS {
            shortcuts_list = shortcuts_list.child(Self::render_shortcut_row(*id, description, cx));
        }
        shortcuts_list = shortcuts_list.child(Self::keymap_file_row(cx));
        shortcuts_card = shortcuts_card.child(shortcuts_list);
        section = section.child(shortcuts_card);

        let config_path = rgitui_settings::settings_path();
        let config_path_display = config_path.display().to_string();
        let config_dir_path = config_dir();
        let mut config_card = Self::setting_card(cx);
        config_card = config_card.child(
            div()
                .v_flex()
                .gap(px(8.))
                .child(Self::setting_label(
                    t!("settings.config.title"),
                    t!("settings.config.description"),
                ))
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(SharedString::from(config_path_display))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(
                            Button::new("reveal-config-dir", t!("settings.reveal"))
                                .style(ButtonStyle::Subtle)
                                .size(ButtonSize::Compact)
                                .icon(IconName::Folder)
                                .on_click(move |_: &ClickEvent, _, _cx| {
                                    #[cfg(target_os = "windows")]
                                    {
                                        let _ = std::process::Command::new("explorer")
                                            .arg(&config_dir_path)
                                            .spawn();
                                    }
                                    #[cfg(target_os = "macos")]
                                    {
                                        let _ = std::process::Command::new("open")
                                            .arg(&config_dir_path)
                                            .spawn();
                                    }
                                    #[cfg(target_os = "linux")]
                                    {
                                        let _ = std::process::Command::new("xdg-open")
                                            .arg(&config_dir_path)
                                            .spawn();
                                    }
                                }),
                        ),
                ),
        );
        section = section.child(config_card);

        section
    }

    /// One quick-reference row: the command's description and the keystroke the
    /// keymap currently binds it to.
    ///
    /// A binding the user defined is tinted and labelled, matching the badge in
    /// the full shortcut reference. The description is translated; the keystroke
    /// comes from the keymap in force and is never translated.
    fn render_shortcut_row(
        id: CommandId,
        description: &'static str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();
        let summary = crate::keymap::summary(cx);
        let is_user_defined = summary.is_user_defined(id);
        let shortcut = summary
            .display(id)
            .unwrap_or_else(|| crate::keymap::display::UNBOUND.to_owned());
        let color = if is_user_defined {
            Color::Info
        } else {
            Color::Muted
        };

        div()
            .h_flex()
            .w_full()
            .items_center()
            .gap(px(6.))
            .py(px(4.))
            .child(
                Label::new(rgitui_i18n::translate(description))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .when(is_user_defined, |row| {
                row.child(
                    Label::new("keymap.json")
                        .size(LabelSize::XSmall)
                        .color(Color::Info),
                )
            })
            .child(
                div()
                    .h_flex()
                    .h(rems_from_px(22.))
                    .px(px(8.))
                    .rounded_small()
                    .bg(colors.hint_background)
                    .items_center()
                    .child(
                        Label::new(SharedString::from(shortcut))
                            .size(LabelSize::XSmall)
                            .color(color)
                            .weight(FontWeight::SEMIBOLD),
                    ),
            )
    }

    /// The `keymap.json` path plus a button that opens it, creating the file with
    /// a commented starter when it does not exist yet.
    fn keymap_file_row(cx: &Context<Self>) -> impl IntoElement {
        let path = crate::keymap::keymap_path();
        let path_display = path.display().to_string();
        let editor_command = cx
            .try_global::<SettingsState>()
            .map(|state| state.settings().editor_command.clone())
            .unwrap_or_default();

        div()
            .h_flex()
            .w_full()
            .items_center()
            .gap(px(8.))
            .pt(px(8.))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(SharedString::from(path_display))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .child(
                Button::new("open-keymap-file", t!("common.edit_keymap"))
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Settings)
                    .on_click(
                        move |_: &ClickEvent, _, _cx| match crate::keymap::ensure_keymap_file() {
                            Ok(path) => {
                                crate::workspace::open_editor(&path, &editor_command);
                            }
                            Err(error) => log::error!(
                                "keymap: could not create {}: {error}",
                                crate::keymap::keymap_path().display()
                            ),
                        },
                    ),
            )
    }
}

impl SettingsView {
    /// Re-translate the API key placeholders, which name their provider and so
    /// are built once in `new` rather than given a message key.
    fn translate_placeholders(&mut self, cx: &mut Context<Self>) {
        for (provider, editor) in &self.ai_key_editors {
            let placeholder = t!(
                "settings.ai.key.placeholder",
                provider = provider.display_name()
            );
            editor.update(cx, |ed, _| ed.set_placeholder(placeholder));
        }
        self.refresh_font_options(cx);
    }

    /// Build the inner sidebar+content layout for the standalone
    /// `SettingsWindow` host. The host provides its own close affordance.
    pub fn render_window_body(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Give wrapping text a definite width during GPUI's measurement pass.
        // A percentage width beneath the scroll container is resolved too late
        // by the macOS text system and can cache a one-glyph wrap width.
        let rem = window.rem_size();
        let page_width =
            (window.bounds().size.width - scaled_px(SETTINGS_SIDEBAR_WIDTH, rem)).max(px(0.));
        // Kept narrow enough that a control stays near the text it belongs to.
        let content_width = (page_width - px(SETTINGS_CONTENT_PADDING * 2.))
            .clamp(px(0.), scaled_px(SETTINGS_CONTENT_WIDTH, rem));
        let mut content_container = div().v_flex().w(content_width).min_w_0().gap(px(16.));

        let content = match self.active_section {
            SettingsSection::Theme => {
                let wide = content_width >= scaled_px(THEME_COLUMNS_WIDTH, rem);
                self.render_appearance_section(wide, cx).into_any_element()
            }
            SettingsSection::EditorDiff => self.render_diff_section(cx).into_any_element(),
            SettingsSection::Ai => self.render_ai_section(cx).into_any_element(),
            SettingsSection::Auth => self.render_accounts_section(cx).into_any_element(),
            SettingsSection::General => self.render_general_section(cx).into_any_element(),
        };
        content_container = content_container.child(content);

        let sidebar = self.render_sidebar(cx);
        let colors = cx.colors();
        // The title names the page. Every section previously rendered the
        // literal string "Preferences", so the most prominent text on screen
        // carried no information at all.
        let (page_title, page_subtitle) = match self.active_section {
            SettingsSection::Theme => (
                t!("settings.nav.appearance"),
                t!("settings.theme_page.description"),
            ),
            SettingsSection::EditorDiff => (
                t!("settings.nav.editor"),
                t!("settings.editor_page.description"),
            ),
            SettingsSection::Ai => (t!("settings.nav.ai"), t!("settings.ai_page.description")),
            SettingsSection::Auth => (
                t!("settings.accounts.title"),
                t!("settings.accounts.description"),
            ),
            SettingsSection::General => (
                t!("settings.nav.general"),
                t!("settings.general_page.description"),
            ),
        };

        let mut header = div()
            .v_flex()
            .w_full()
            .gap(px(12.))
            .px(px(SETTINGS_CONTENT_PADDING))
            .py(px(20.))
            .bg(colors.surface_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .v_flex()
                    .w(content_width)
                    .gap(px(2.))
                    .child(Label::new(page_title).heading())
                    .child(
                        Label::new(page_subtitle)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            // There is no Save button: every control on this page commits on
            // change, and text inputs flush on Enter and on blur. What is left
            // to say — a sign-in code, a reason a paste was refused — gets a
            // row of its own, so it never squeezes the description.
            .when_some(self.feedback_message.clone(), |el, message| {
                let (icon, color) = if self.feedback_is_error {
                    (IconName::AlertTriangle, Color::Error)
                } else {
                    (IconName::Info, Color::Muted)
                };
                el.child(
                    div()
                        .id("settings-feedback")
                        .flex()
                        .flex_row()
                        .items_start()
                        .w(content_width)
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_none()
                                .pt(px(2.))
                                .child(Icon::new(icon).size(IconSize::Small).color(color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(message).caption().color(color)),
                        ),
                )
            });

        // The sticky status strip lives here, in the header block outside the
        // scroll child, so it never scrolls away and never shifts the layout.
        // The inline banner it replaces was injected into this column and
        // pushed the whole scroll body down on every save.
        if self.active_section == SettingsSection::Ai {
            header = header.child(
                div()
                    .w(content_width)
                    .child(self.render_ai_status_strip(cx)),
            );
        }

        div()
            .h_flex()
            .items_stretch()
            .size_full()
            .child(sidebar)
            .child(
                div()
                    .id("settings-page-shell")
                    .v_flex()
                    .w(page_width)
                    .min_h_0()
                    .min_w_0()
                    .child(header)
                    .child(
                        div()
                            .id("settings-content")
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .min_w_0()
                            .p(px(SETTINGS_CONTENT_PADDING))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .track_scroll(&self.content_scroll)
                            .child(content_container),
                    )
                    .child(
                        Scrollbar::vertical("settings-scrollbar", self.content_scroll.clone())
                            .overlay(),
                    ),
            )
            .into_any_element()
    }
}

/// The page is drawn by [`super::SettingsWindow`]; a test opens it alone.
#[cfg(test)]
impl gpui::Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_window_body(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_reference_descriptions_match_the_command_doc_comments() {
        for (id, description) in QUICK_REFERENCE_COMMANDS {
            assert_eq!(
                rgitui_i18n::translate(description).as_ref(),
                id.description(),
                "{id:?}"
            );
        }
    }

    #[test]
    fn every_page_round_trips_through_its_stored_name() {
        for section in [
            SettingsSection::Theme,
            SettingsSection::EditorDiff,
            SettingsSection::Ai,
            SettingsSection::Auth,
            SettingsSection::General,
        ] {
            assert_eq!(SettingsSection::from_id(section.id()), Some(section));
        }
        assert_eq!(SettingsSection::from_id("removed-page"), None);
    }

    // ── pasted secrets ────────────────────────────────────────────

    #[test]
    fn a_clean_secret_is_trimmed_and_accepted() {
        assert_eq!(
            sanitize_pasted_secret("  sk-ant-abc123  "),
            Ok("sk-ant-abc123".to_string())
        );
    }

    /// The old code took `text.lines().next()`, so a key that arrived wrapped
    /// across lines was silently truncated while the UI reported success — and
    /// then 401'd at request time.
    #[test]
    fn a_multi_line_paste_is_refused_rather_than_silently_truncated() {
        let result = sanitize_pasted_secret("sk-ant-abc\n123def");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("more than one line"));
    }

    #[test]
    fn a_paste_with_embedded_spaces_is_refused() {
        assert!(sanitize_pasted_secret("sk-ant abc").is_err());
    }

    #[test]
    fn an_empty_paste_says_so() {
        assert!(sanitize_pasted_secret("").is_err());
        assert!(sanitize_pasted_secret("   \n  ").is_err());
    }

    #[test]
    fn a_trailing_newline_alone_does_not_make_a_paste_multi_line() {
        assert_eq!(
            sanitize_pasted_secret("sk-ant-abc123\n"),
            Ok("sk-ant-abc123".to_string())
        );
    }

    // ── masked tail ───────────────────────────────────────────────

    /// The last four characters are what make "is this the right key?"
    /// answerable without unmasking the whole secret.
    #[test]
    fn the_masked_tail_shows_only_the_last_four_characters() {
        assert_eq!(masked_tail("sk-ant-api03-longvalueZK7q"), "••••ZK7q");
    }

    #[test]
    fn a_short_secret_still_masks_its_prefix() {
        assert_eq!(masked_tail("ab"), "••••ab");
    }

    #[test]
    fn an_absent_secret_renders_nothing_rather_than_bare_dots() {
        assert_eq!(masked_tail(""), "");
        assert_eq!(masked_tail("   "), "");
    }

    #[test]
    fn a_multibyte_secret_does_not_split_a_character() {
        // Four chars, not four bytes.
        assert_eq!(masked_tail("key-日本語で"), "••••日本語で");
    }

    // ── relative age ──────────────────────────────────────────────

    #[test]
    fn a_verification_age_reads_the_way_a_person_would_say_it() {
        use std::time::Duration;
        assert_eq!(relative_age(Duration::from_secs(0)), "just now");
        assert_eq!(relative_age(Duration::from_secs(44)), "just now");
        assert_eq!(relative_age(Duration::from_secs(60)), "1 min ago");
        assert_eq!(relative_age(Duration::from_secs(120)), "2 min ago");
        assert_eq!(relative_age(Duration::from_secs(3 * 3600)), "3 h ago");
        assert_eq!(relative_age(Duration::from_secs(3 * 86_400)), "3 d ago");
    }

    #[test]
    fn relative_age_rounds_to_the_nearest_unit_rather_than_truncating() {
        use std::time::Duration;
        assert_eq!(relative_age(Duration::from_secs(90)), "2 min ago");
        assert_eq!(relative_age(Duration::from_secs(100 * 60)), "2 h ago");
    }

    // ── pill-group keyboard navigation ────────────────────────────

    #[test]
    fn arrow_keys_step_through_a_pill_group() {
        let options = ["conventional", "descriptive", "brief"];
        assert_eq!(
            adjacent_option(&options, "conventional", 1),
            Some("descriptive")
        );
        assert_eq!(adjacent_option(&options, "brief", -1), Some("descriptive"));
    }

    /// Clamping rather than wrapping: jumping from the last option back to the
    /// first makes it easy to overshoot a setting without noticing.
    #[test]
    fn arrow_keys_clamp_at_both_ends() {
        let options = ["a", "b"];
        assert_eq!(adjacent_option(&options, "b", 1), None);
        assert_eq!(adjacent_option(&options, "a", -1), None);
    }

    #[test]
    fn a_selection_that_is_not_in_the_group_has_no_neighbour() {
        let options = ["a", "b"];
        assert_eq!(adjacent_option(&options, "z", 1), None);
        assert_eq!(adjacent_option::<&str>(&[], "a", 1), None);
    }

    #[test]
    fn the_credential_store_is_named_for_this_platform() {
        assert!(!credential_store_name().is_empty());
    }

    mod headless {
        use rgitui_test_support::ViewTest;

        use super::*;

        fn open(init: fn(&mut gpui::App)) -> ViewTest<SettingsView> {
            ViewTest::open(move |_, cx| {
                init(cx);
                SettingsView::new(cx)
            })
        }

        fn type_key(view: &mut ViewTest<SettingsView>, key: &str) -> bool {
            view.update(|view, _, cx| {
                let editor = view.ai_key_editors[&AiProvider::Anthropic].clone();
                editor.update(cx, |editor, cx| editor.set_text(key, cx));
                view.save_settings(cx)
            })
        }

        #[test]
        fn a_key_the_keyring_refuses_is_reported_and_holds_up_no_other_setting() {
            let mut view = open(rgitui_settings::init_test_without_keyring);
            view.update(|view, _, _| view.confirm_destructive_operations = false);
            assert!(!type_key(&mut view, "sk-ant-1"));
            view.read(|view, cx| {
                let settings = cx.global::<SettingsState>().settings();
                assert!(!settings.confirm_destructive_operations, "saved anyway");
                assert!(!settings.ai.has_key_for(AiProvider::Anthropic));
                assert!(view.ai_key_save_error.contains_key(&AiProvider::Anthropic));
                assert_ne!(
                    view.ai_keys_loaded.get(&AiProvider::Anthropic),
                    Some(&"sk-ant-1".to_string()),
                    "tried again with the next save"
                );
            });
        }

        #[test]
        fn a_stored_key_reports_nothing() {
            let mut view = open(rgitui_settings::init_test);
            assert!(type_key(&mut view, "sk-ant-1"));
            view.read(|view, cx| {
                assert!(view.ai_key_save_error.is_empty());
                assert!(cx
                    .global::<SettingsState>()
                    .settings()
                    .ai
                    .has_key_for(AiProvider::Anthropic));
            });
        }
    }
}
