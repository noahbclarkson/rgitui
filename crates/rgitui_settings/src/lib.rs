mod secrets;
mod store;

pub use secrets::SecretError;
pub use store::LoadWarning;

use anyhow::Result;
use chrono::{DateTime, Utc};
use gpui::{App, Global};
use secrets::{MemoryStore, SecretStore, SystemKeyring};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use store::{InstanceLock, StoredFile};
use uuid::Uuid;

/// Controls the compactness of the UI layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Compactness {
    Compact,
    #[default]
    Default,
    Comfortable,
}

/// How diffs are displayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiffViewMode {
    #[default]
    Unified,
    SideBySide,
}

impl fmt::Display for DiffViewMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiffViewMode::Unified => write!(f, "Unified"),
            DiffViewMode::SideBySide => write!(f, "Side-by-Side"),
        }
    }
}

/// Controls whether light or dark themes are shown in the theme picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppearanceMode {
    #[default]
    Auto,
    Light,
    Dark,
}

impl fmt::Display for AppearanceMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppearanceMode::Auto => write!(f, "Auto"),
            AppearanceMode::Light => write!(f, "Light"),
            AppearanceMode::Dark => write!(f, "Dark"),
        }
    }
}

impl FromStr for AppearanceMode {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "auto" => Ok(AppearanceMode::Auto),
            "light" => Ok(AppearanceMode::Light),
            "dark" => Ok(AppearanceMode::Dark),
            _ => Err(format!("Unknown appearance mode: {}", s)),
        }
    }
}

impl FromStr for DiffViewMode {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().replace('-', "_").as_str() {
            "unified" => Ok(DiffViewMode::Unified),
            "side_by_side" | "side by side" => Ok(DiffViewMode::SideBySide),
            _ => Err(format!("Unknown diff view mode: {}", s)),
        }
    }
}

/// Which whitespace the diff marks: `·` for a space, `→` for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WhitespaceDisplay {
    #[default]
    Off,
    /// Only the whitespace at the end of a line.
    Trailing,
    All,
}

impl WhitespaceDisplay {
    pub const ALL: [WhitespaceDisplay; 3] = [Self::Off, Self::Trailing, Self::All];
}

/// Which differences in whitespace the diff leaves out. Any but `None` makes
/// the diff disagree with the one staging is built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IgnoreWhitespace {
    #[default]
    None,
    /// Whitespace at the end of a line (`git diff --ignore-space-at-eol`).
    AtEndOfLine,
    /// Changes in the amount of whitespace (`git diff -b`).
    Amount,
    /// All whitespace (`git diff -w`).
    All,
}

impl IgnoreWhitespace {
    pub const ALL: [IgnoreWhitespace; 4] = [Self::None, Self::AtEndOfLine, Self::Amount, Self::All];
}

/// How many unchanged lines the diff shows around each change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContextLines {
    Zero,
    /// git's own default.
    #[default]
    Three,
    Ten,
    TwentyFive,
    /// Every line of the file, as one hunk.
    WholeFile,
}

impl ContextLines {
    pub const ALL: [ContextLines; 5] = [
        Self::Zero,
        Self::Three,
        Self::Ten,
        Self::TwentyFive,
        Self::WholeFile,
    ];

    /// The number of lines, or `None` for the whole file.
    pub fn lines(self) -> Option<u32> {
        match self {
            Self::Zero => Some(0),
            Self::Three => Some(3),
            Self::Ten => Some(10),
            Self::TwentyFive => Some(25),
            Self::WholeFile => None,
        }
    }
}

/// How finely the changes inside a changed line are marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WordDiff {
    Off,
    #[default]
    Words,
    Characters,
}

impl WordDiff {
    pub const ALL: [WordDiff; 3] = [Self::Off, Self::Words, Self::Characters];
}

/// How many columns apart the diff's tab stops are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabWidth {
    Two,
    #[default]
    Four,
    Eight,
}

impl TabWidth {
    pub const ALL: [TabWidth; 3] = [Self::Two, Self::Four, Self::Eight];

    pub fn columns(self) -> usize {
        match self {
            Self::Two => 2,
            Self::Four => 4,
            Self::Eight => 8,
        }
    }
}

/// The algorithm libgit2 pairs the two versions' lines with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiffAlgorithm {
    /// Myers, git's default.
    #[default]
    Default,
    Patience,
    /// Myers, spending extra time to find the smallest diff.
    Minimal,
}

impl DiffAlgorithm {
    pub const ALL: [DiffAlgorithm; 3] = [Self::Default, Self::Patience, Self::Minimal];
}

/// The `syntax_theme` value that derives the code colours from the UI theme.
pub const AUTO_SYNTAX_THEME: &str = "auto";

fn default_syntax_theme() -> String {
    AUTO_SYNTAX_THEME.into()
}

/// How diffs are shown and computed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffSettings {
    pub view_mode: DiffViewMode,
    /// Wrap long lines in the unified diff and the whole file.
    pub wrap_lines: bool,
    /// Wrap long lines in the side-by-side diff, whose halves cut off most of
    /// them, and with them often the change itself.
    pub wrap_lines_in_split: bool,
    pub show_line_numbers: bool,
    pub show_whitespace: WhitespaceDisplay,
    pub ignore_whitespace: IgnoreWhitespace,
    pub context_lines: ContextLines,
    pub word_diff: WordDiff,
    pub tab_width: TabWidth,
    pub algorithm: DiffAlgorithm,
    /// [`AUTO_SYNTAX_THEME`], or the name of a bundled syntax theme.
    pub syntax_theme: String,
}

impl Default for DiffSettings {
    fn default() -> Self {
        Self {
            view_mode: DiffViewMode::default(),
            wrap_lines: false,
            wrap_lines_in_split: true,
            show_line_numbers: true,
            show_whitespace: WhitespaceDisplay::default(),
            ignore_whitespace: IgnoreWhitespace::default(),
            context_lines: ContextLines::default(),
            word_diff: WordDiff::default(),
            tab_width: TabWidth::default(),
            algorithm: DiffAlgorithm::default(),
            syntax_theme: default_syntax_theme(),
        }
    }
}

impl DiffSettings {
    /// The options that change the diff itself rather than how it is drawn.
    pub fn content_options(&self) -> DiffContentOptions {
        DiffContentOptions {
            ignore_whitespace: self.ignore_whitespace,
            context_lines: self.context_lines,
            algorithm: self.algorithm,
        }
    }
}

/// The options a diff is computed under: a diff computed under other ones has
/// other hunks, so they are part of every key a diff is cached under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DiffContentOptions {
    pub ignore_whitespace: IgnoreWhitespace,
    pub context_lines: ContextLines,
    pub algorithm: DiffAlgorithm,
}

impl DiffContentOptions {
    /// Whether whitespace changes are left out, so the hunks shown are not
    /// the ones a patch for staging is built from.
    pub fn ignores_whitespace(&self) -> bool {
        self.ignore_whitespace != IgnoreWhitespace::None
    }
}

/// The visual style used for the commit graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GraphStyle {
    Rails,
    #[default]
    Curved,
    Angular,
}

impl fmt::Display for GraphStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphStyle::Rails => write!(f, "Rails"),
            GraphStyle::Curved => write!(f, "Curved"),
            GraphStyle::Angular => write!(f, "Angular"),
        }
    }
}

impl FromStr for GraphStyle {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "rails" => Ok(GraphStyle::Rails),
            "curved" => Ok(GraphStyle::Curved),
            "angular" => Ok(GraphStyle::Angular),
            _ => Err(format!("Unknown graph style: {}", s)),
        }
    }
}

/// One way of recognising an AI agent in a commit's author, committer or
/// co-author trailers: a case-insensitive substring of the name and/or of the
/// email. A pattern with both set needs both to match; one with neither
/// matches nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentPattern {
    /// The agent's name as the graph shows it, e.g. "Claude".
    pub label: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
}

/// What the commit graph's rows show, chosen in its own Display Settings menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphDisplaySettings {
    /// How many characters of each hash are shown, 0 for the length git
    /// abbreviates to.
    pub sha_length: u8,
    pub author_column: bool,
    /// The author's email after their name.
    pub author_email: bool,
    pub date_column: bool,
    /// Dates rather than how long ago.
    pub absolute_dates: bool,
    pub avatars: bool,
    pub lanes: bool,
    pub ref_badges: bool,
}

impl Default for GraphDisplaySettings {
    fn default() -> Self {
        Self {
            sha_length: 0,
            author_column: true,
            author_email: false,
            date_column: true,
            absolute_dates: false,
            avatars: true,
            lanes: true,
            ref_badges: true,
        }
    }
}

/// Where the commit graph shows who wrote each commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GraphNodeStyle {
    /// Each commit's node in the lane column is its author's avatar.
    #[default]
    Avatars,
    /// Nodes are plain dots, so merges and branch points stay visible, and a
    /// small avatar sits before the author's name instead.
    Dots,
}

/// How often the application should automatically fetch from remotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoFetchInterval {
    #[default]
    Disabled,
    OneMinute,
    FiveMinutes,
    FifteenMinutes,
    ThirtyMinutes,
}

impl AutoFetchInterval {
    /// Every interval, in the order the settings UI lists them.
    pub const ALL: &'static [AutoFetchInterval] = &[
        AutoFetchInterval::Disabled,
        AutoFetchInterval::OneMinute,
        AutoFetchInterval::FiveMinutes,
        AutoFetchInterval::FifteenMinutes,
        AutoFetchInterval::ThirtyMinutes,
    ];

    /// Minutes between fetches, or 0 while automatic fetching is off.
    pub fn minutes(self) -> usize {
        match self {
            AutoFetchInterval::Disabled => 0,
            AutoFetchInterval::OneMinute => 1,
            AutoFetchInterval::FiveMinutes => 5,
            AutoFetchInterval::FifteenMinutes => 15,
            AutoFetchInterval::ThirtyMinutes => 30,
        }
    }
}

impl fmt::Display for AutoFetchInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AutoFetchInterval::Disabled => write!(f, "Disabled"),
            AutoFetchInterval::OneMinute => write!(f, "1 min"),
            AutoFetchInterval::FiveMinutes => write!(f, "5 min"),
            AutoFetchInterval::FifteenMinutes => write!(f, "15 min"),
            AutoFetchInterval::ThirtyMinutes => write!(f, "30 min"),
        }
    }
}

impl FromStr for AutoFetchInterval {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "disabled" => Ok(AutoFetchInterval::Disabled),
            "1 min" | "one_minute" => Ok(AutoFetchInterval::OneMinute),
            "5 min" | "five_minutes" => Ok(AutoFetchInterval::FiveMinutes),
            "15 min" | "fifteen_minutes" => Ok(AutoFetchInterval::FifteenMinutes),
            "30 min" | "thirty_minutes" => Ok(AutoFetchInterval::ThirtyMinutes),
            _ => Err(format!("Unknown auto-fetch interval: {}", s)),
        }
    }
}

/// What a pull does when tracked files have uncommitted changes.
///
/// Untracked files never count: git refuses on its own, naming the file, when
/// a pull would overwrite one, and neither a stash nor a clean-tree check
/// covers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PullLocalChanges {
    /// Run the pull and leave the decision to git, which refuses only when an
    /// incoming commit touches a file with uncommitted changes. Git's own
    /// `merge.autoStash` and `rebase.autoStash` settings apply.
    #[default]
    GitDecides,
    /// Pull with `--autostash`: git stashes the changes, integrates the remote
    /// branch, and reapplies them.
    Autostash,
    /// Refuse to pull until the changes are committed, stashed or discarded.
    RequireClean,
}

/// What a pull does when the branch and its remote counterpart each have
/// commits the other lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PullDiverged {
    /// Do what `pull.rebase` and `pull.ff` say. With neither set, git refuses
    /// to choose and the pull offers both.
    #[default]
    GitConfig,
    /// Merge the remote commits (`--no-rebase`).
    Merge,
    /// Replay the local commits on top of the remote ones (`--rebase`).
    Rebase,
}

impl Compactness {
    pub fn multiplier(&self) -> f32 {
        match self {
            Compactness::Compact => 0.75,
            Compactness::Default => 1.0,
            Compactness::Comfortable => 1.25,
        }
    }

    pub fn spacing(&self, base: f32) -> f32 {
        base * self.multiplier()
    }
}

impl fmt::Display for Compactness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Compactness::Compact => write!(f, "Compact"),
            Compactness::Default => write!(f, "Default"),
            Compactness::Comfortable => write!(f, "Comfortable"),
        }
    }
}

impl FromStr for Compactness {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "compact" => Ok(Compactness::Compact),
            "default" => Ok(Compactness::Default),
            "comfortable" => Ok(Compactness::Comfortable),
            _ => Err(format!("Unknown compactness value: {}", s)),
        }
    }
}

/// Application settings persisted to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_settings_version")]
    pub version: u32,
    #[serde(default = "default_theme")]
    pub theme: String,
    /// UI language: `system` to follow the OS, or a locale id such as `zh-CN`.
    /// Resolved against the available locales by `rgitui_i18n`.
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub ui_font: String,
    /// Family for code, hashes and paths; empty for the bundled default.
    #[serde(default)]
    pub code_font: String,
    /// Size of code text in pixels.
    #[serde(default = "default_code_font_size")]
    pub code_font_size: u32,
    /// Let the code font join character sequences such as `->` or `##` into
    /// ligatures.
    #[serde(default)]
    pub code_font_ligatures: bool,
    /// Theme used in the Light appearance, and by Auto while the system is
    /// light; empty for the default light theme.
    #[serde(default)]
    pub light_theme: String,
    /// Theme used in the Dark appearance, and by Auto while the system is
    /// dark; empty for the default dark theme.
    #[serde(default)]
    pub dark_theme: String,
    /// Accent colour as `#rrggbb` replacing the theme's own; empty to keep it.
    #[serde(default)]
    pub accent_color: String,
    #[serde(default)]
    pub ai: AiSettings,
    #[serde(default)]
    pub git: GitSettings,
    #[serde(default)]
    pub recent_repos: Vec<PathBuf>,
    #[serde(default = "default_max_recent")]
    pub max_recent_repos: usize,
    #[serde(default)]
    pub last_workspace: Vec<PathBuf>,
    #[serde(default)]
    pub layout: LayoutSettings,
    #[serde(default)]
    pub workspaces: Vec<StoredWorkspace>,
    #[serde(default)]
    pub active_workspace_id: Option<String>,
    #[serde(default)]
    pub clean_exit: bool,
    #[serde(default)]
    pub compactness: Compactness,
    #[serde(default = "default_appearance_mode")]
    pub appearance_mode: AppearanceMode,
    #[serde(default)]
    pub terminal_command: String,
    #[serde(default)]
    pub editor_command: String,
    #[serde(default = "default_font_size")]
    pub font_size: u32,
    /// How diffs are shown and computed.
    #[serde(default)]
    pub diff: DiffSettings,
    /// Where older versions kept three of the diff settings. Read from such a
    /// file, never written, and moved into `diff` by
    /// [`AppSettings::adopt_legacy_diff_settings`].
    #[serde(default, rename = "show_line_numbers_in_diff", skip_serializing)]
    legacy_show_line_numbers_in_diff: Option<bool>,
    #[serde(default, rename = "diff_view_mode", skip_serializing)]
    legacy_diff_view_mode: Option<DiffViewMode>,
    #[serde(default, rename = "diff_wrap_lines", skip_serializing)]
    legacy_diff_wrap_lines: Option<bool>,
    #[serde(default)]
    pub graph_style: GraphStyle,
    #[serde(default)]
    pub graph_node_style: GraphNodeStyle,
    #[serde(default = "default_show_subject_column")]
    pub show_subject_column: bool,
    #[serde(default)]
    pub graph_display: GraphDisplaySettings,
    #[serde(default = "default_author_column_width")]
    pub author_column_width: f32,
    #[serde(default = "default_date_column_width")]
    pub date_column_width: f32,
    /// Widest the commit graph column may grow, in pixels. The column fits the
    /// lanes on screen up to this width and clips anything further right.
    #[serde(default = "default_graph_column_max_width")]
    pub graph_column_max_width: f32,
    #[serde(default)]
    pub auto_fetch_interval: AutoFetchInterval,
    /// What Pull does when tracked files have uncommitted changes.
    #[serde(default)]
    pub pull_local_changes: PullLocalChanges,
    /// What Pull does when both sides have new commits.
    #[serde(default)]
    pub pull_diverged: PullDiverged,
    #[serde(default = "default_confirm_destructive")]
    pub confirm_destructive_operations: bool,
    #[serde(default = "default_auto_check_updates")]
    pub auto_check_updates: bool,
    /// Fetch avatars over the network, for commit authors and GitHub users.
    /// While off, none is requested and none remembered is drawn.
    #[serde(default = "default_fetch_avatars")]
    pub fetch_avatars: bool,
    /// Load images in pull requests, issues and comments wherever they are
    /// hosted. While off, only those GitHub hosts load by themselves, since
    /// anyone who can comment could otherwise learn who reads it and when;
    /// the others load when clicked.
    #[serde(default)]
    pub load_third_party_images: bool,
    /// Timestamp of the most recent successful GitHub release check. Used to
    /// throttle background update polling so restarts don't spam the API.
    #[serde(default)]
    pub last_update_check_at: Option<DateTime<Utc>>,
    #[serde(default = "default_commit_limit")]
    pub commit_limit: usize,
    #[serde(default)]
    pub watch_all_worktrees: bool,
    /// Patterns that mark a commit as written by an AI agent, tried before the
    /// built-in ones (`rgitui_git::agents`), so a user can add an agent or
    /// relabel one.
    #[serde(default)]
    pub agent_patterns: Vec<AgentPattern>,
    /// Show each staged and unstaged file's added and removed line counts in
    /// the sidebar. Off by default: counting them diffs every changed file on
    /// each status refresh.
    #[serde(default)]
    pub show_change_line_stats: bool,
    /// Turn off transitions (dialogs and menus fading in, chevrons turning,
    /// spinners rotating). Applied through gpui's `App::set_reduce_motion`,
    /// which every animation in the app respects.
    #[serde(default)]
    pub reduce_motion: bool,
    /// Last known position/size of the standalone Settings window. Restored
    /// on next open if the saved origin still falls within a connected display.
    #[serde(default)]
    pub settings_window_bounds: Option<SavedWindowBounds>,
    /// Where the main window was and whether it was maximised when the app
    /// last ran, so the next launch opens it the same way.
    #[serde(default)]
    pub main_window: Option<SavedMainWindow>,
    /// The Settings page last shown (`appearance`, `ai`, `auth`, `general`),
    /// so the window reopens where the user left it.
    #[serde(default)]
    pub settings_window_page: Option<String>,
}

/// Serializable rectangle in screen coordinates. Used to persist window
/// geometry across sessions independently of GPUI's `Bounds<Pixels>`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The main window's placement: its bounds when not maximised (the size it
/// restores to when it is), whether it was maximised, and the display it was
/// on.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedMainWindow {
    pub bounds: SavedWindowBounds,
    #[serde(default)]
    pub maximized: bool,
    /// The platform's identifier for the display, which only means something
    /// while that display stays connected.
    #[serde(default)]
    pub display_id: Option<u64>,
}

/// Current settings version. Increment when making breaking changes.
const CURRENT_SETTINGS_VERSION: u32 = 3;

fn default_settings_version() -> u32 {
    CURRENT_SETTINGS_VERSION
}

fn default_theme() -> String {
    "Catppuccin Mocha".into()
}

/// New installs follow the OS language; existing settings files without the
/// field do too, so an upgrade picks up a translation automatically when one
/// ships for the user's language.
fn default_language() -> String {
    "system".into()
}

fn default_appearance_mode() -> AppearanceMode {
    AppearanceMode::Auto
}

fn default_font_size() -> u32 {
    14
}

fn default_code_font_size() -> u32 {
    12
}

fn default_show_subject_column() -> bool {
    true
}

fn default_author_column_width() -> f32 {
    140.0
}

fn default_date_column_width() -> f32 {
    100.0
}

/// Room for twelve lanes, matching the graph column's own sizing: one lane of
/// slack plus the left padding.
fn default_graph_column_max_width() -> f32 {
    270.0
}

fn default_confirm_destructive() -> bool {
    true
}

fn default_fetch_avatars() -> bool {
    true
}

fn default_auto_check_updates() -> bool {
    true
}

fn default_commit_limit() -> usize {
    1000
}

/// A persisted local workspace snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredWorkspace {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub repos: Vec<PathBuf>,
    #[serde(default)]
    pub active_repo_index: usize,
    #[serde(default)]
    pub layout: LayoutSettings,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "utc_now")]
    pub last_opened_at: DateTime<Utc>,
    /// Pinned workspaces are listed first and never pruned.
    #[serde(default)]
    pub pinned: bool,
    /// Whether the user chose the name. A name derived from the repositories
    /// follows them as they change; a chosen one is kept.
    #[serde(default)]
    pub named_by_user: bool,
}

/// The view shown in the right column above the commit panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RightPanelTab {
    #[default]
    Details,
    Issues,
    PullRequests,
    BranchHealth,
    Stashes,
}

/// Persisted layout dimensions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutSettings {
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_detail_panel_width")]
    pub detail_panel_width: f32,
    #[serde(default = "default_diff_viewer_height")]
    pub diff_viewer_height: f32,
    #[serde(default = "default_commit_input_height")]
    pub commit_input_height: f32,
    /// Whether the commit graph is hidden, handing its space to the bottom
    /// panel. Files written before the option existed load with it off.
    #[serde(default)]
    pub graph_hidden: bool,
    /// Whether the left sidebar is hidden.
    #[serde(default)]
    pub sidebar_hidden: bool,
    /// Whether the right column (details, issues, the commit panel) is hidden.
    #[serde(default)]
    pub right_panel_hidden: bool,
    /// The view the right column shows.
    #[serde(default)]
    pub right_panel_tab: RightPanelTab,
    /// The sidebar sections left open, by id, or `None` for the defaults.
    #[serde(default)]
    pub sidebar_sections: Option<Vec<String>>,
    /// How tall the commit details above the changed-files list are, in
    /// logical pixels, when dragged; `None` splits the details panel
    /// automatically.
    #[serde(default)]
    pub detail_metadata_height: Option<f32>,
}

fn default_sidebar_width() -> f32 {
    276.0
}
fn default_detail_panel_width() -> f32 {
    352.0
}
fn default_diff_viewer_height() -> f32 {
    345.0
}
fn default_commit_input_height() -> f32 {
    385.0
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            sidebar_width: default_sidebar_width(),
            detail_panel_width: default_detail_panel_width(),
            diff_viewer_height: default_diff_viewer_height(),
            commit_input_height: default_commit_input_height(),
            graph_hidden: false,
            sidebar_hidden: false,
            right_panel_hidden: false,
            right_panel_tab: RightPanelTab::default(),
            sidebar_sections: None,
            detail_metadata_height: None,
        }
    }
}

fn default_max_recent() -> usize {
    20
}

/// How many workspaces named after their repositories are kept. Every new set
/// of open repositories saves one, so without a limit the list only grows.
const MAX_AUTO_NAMED_WORKSPACES: usize = 20;

/// The AI providers rgitui can talk to.
///
/// Persisted by its lowercase id, and the single source of truth for endpoint
/// shape, auth style and default model. Dispatching on a bare string is what
/// let a hand-edited `settings.json` reach the network layer before failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum AiProvider {
    #[default]
    Gemini,
    #[serde(rename = "openai")]
    OpenAi,
    Anthropic,
    #[serde(rename = "deepseek")]
    DeepSeek,
    #[serde(rename = "openrouter")]
    OpenRouter,
    /// AI API (aiapi.network), not to be confused with AI/ML API.
    #[serde(rename = "aiapi-network")]
    AiApiNetwork,
    /// Any OpenAI-compatible server the user runs or chooses: Ollama, LM
    /// Studio, a llama.cpp server, a self-hosted gateway.
    Local,
}

impl AiProvider {
    /// Every provider, in the order the settings UI lists them.
    pub const ALL: &'static [AiProvider] = &[
        AiProvider::Gemini,
        AiProvider::OpenAi,
        AiProvider::Anthropic,
        AiProvider::DeepSeek,
        AiProvider::OpenRouter,
        AiProvider::AiApiNetwork,
        AiProvider::Local,
    ];

    /// The stable id used in `settings.json`, keychain accounts and catalogue
    /// cache filenames. Changing one needs a migration.
    pub fn id(self) -> &'static str {
        match self {
            AiProvider::Gemini => "gemini",
            AiProvider::OpenAi => "openai",
            AiProvider::Anthropic => "anthropic",
            AiProvider::DeepSeek => "deepseek",
            AiProvider::OpenRouter => "openrouter",
            AiProvider::AiApiNetwork => "aiapi-network",
            AiProvider::Local => "local",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            AiProvider::Gemini => "Google Gemini",
            AiProvider::OpenAi => "OpenAI",
            AiProvider::Anthropic => "Anthropic",
            AiProvider::DeepSeek => "DeepSeek",
            AiProvider::OpenRouter => "OpenRouter",
            AiProvider::AiApiNetwork => "AI API (aiapi.network)",
            AiProvider::Local => "Local / custom endpoint",
        }
    }

    /// Parse a persisted id. Case- and whitespace-insensitive, so a hand-edited
    /// `"Anthropic"` resolves instead of silently falling back.
    pub fn from_id(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|provider| provider.id() == normalized)
    }

    /// The GA model a fresh install (or a provider switch with no remembered
    /// choice) uses: cheap, fast and tool-capable, because commit-message
    /// generation does not need a frontier model.
    pub fn default_model(self) -> &'static str {
        match self {
            AiProvider::Gemini => "gemini-3.1-flash-lite",
            AiProvider::OpenAi => "gpt-5.6-luna",
            AiProvider::Anthropic => "claude-haiku-4-5",
            AiProvider::DeepSeek => "deepseek-v4-flash",
            AiProvider::OpenRouter => "google/gemini-3.1-flash-lite",
            AiProvider::AiApiNetwork => "glm-5.3-flash",
            AiProvider::Local => "llama3.2",
        }
    }

    /// Where the user creates an API key for this provider, or `None` when
    /// the provider has no account to create one in.
    pub fn key_url(self) -> Option<&'static str> {
        match self {
            AiProvider::Gemini => Some("https://aistudio.google.com/apikey"),
            AiProvider::OpenAi => Some("https://platform.openai.com/api-keys"),
            AiProvider::Anthropic => Some("https://console.anthropic.com/settings/keys"),
            AiProvider::DeepSeek => Some("https://platform.deepseek.com/api_keys"),
            AiProvider::OpenRouter => Some("https://openrouter.ai/keys"),
            AiProvider::AiApiNetwork => Some("https://aiapi.network/keys"),
            AiProvider::Local => None,
        }
    }

    /// The host requests reach by default. Shown when warning about a
    /// custom base URL so the user sees what they are replacing.
    pub fn default_host(self) -> &'static str {
        match self {
            AiProvider::Gemini => "generativelanguage.googleapis.com",
            AiProvider::OpenAi => "api.openai.com",
            AiProvider::Anthropic => "api.anthropic.com",
            AiProvider::DeepSeek => "api.deepseek.com",
            AiProvider::OpenRouter => "openrouter.ai",
            AiProvider::AiApiNetwork => "api.aiapi.network",
            AiProvider::Local => "localhost:11434",
        }
    }

    /// Whether this provider speaks the OpenAI `/chat/completions` shape.
    /// Only these honour a custom base URL.
    pub fn is_openai_compatible(self) -> bool {
        matches!(
            self,
            AiProvider::OpenAi
                | AiProvider::DeepSeek
                | AiProvider::OpenRouter
                | AiProvider::AiApiNetwork
                | AiProvider::Local
        )
    }
}

/// Where one provider's requests go, when that is not its built-in host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiEndpoint {
    /// Empty means the provider's built-in URL. The default is deliberately
    /// not stored, so it cannot freeze at whatever shipped.
    #[serde(default)]
    pub base_url: String,
    /// Allow plain `http://` to a private-network address (RFC 1918 or a
    /// `.local` host). Loopback never needs it; a public host never gets it.
    #[serde(default)]
    pub allow_insecure_http: bool,
}

/// Emoji in generated commit subjects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommitEmoji {
    #[default]
    None,
    /// One gitmoji at the start of the subject.
    Gitmoji,
}

/// How much body a generated commit message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommitBody {
    None,
    Short,
    #[default]
    Detailed,
}

/// Whether a Conventional Commits subject names a scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommitScope {
    #[default]
    Auto,
    Never,
}

/// How generated commit messages are written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiMessageOptions {
    /// A language name such as "German"; empty means match the repository's
    /// recent commits.
    pub language: String,
    pub emoji: CommitEmoji,
    pub body: CommitBody,
    /// 50 or 72 characters.
    pub subject_limit: usize,
    pub scope: CommitScope,
    /// Appended last to the prompt, so it can override anything before it.
    pub custom_instructions: String,
    /// How many recent commit subjects to show the model as the style to
    /// match, 0 to 20.
    pub style_examples: usize,
    pub temperature: f32,
    pub max_output_tokens: u32,
}

impl AiMessageOptions {
    pub const SUBJECT_LIMITS: [usize; 2] = [50, 72];
    pub const MAX_STYLE_EXAMPLES: usize = 20;
    pub const MAX_OUTPUT_TOKENS: u32 = 32_768;
    pub const MIN_OUTPUT_TOKENS: u32 = 256;

    /// The options with every value brought inside its range, so a
    /// hand-edited file cannot send a request the provider rejects.
    pub fn sanitized(&self) -> Self {
        let mut options = self.clone();
        if !Self::SUBJECT_LIMITS.contains(&options.subject_limit) {
            options.subject_limit = 72;
        }
        options.style_examples = options.style_examples.min(Self::MAX_STYLE_EXAMPLES);
        options.temperature = if options.temperature.is_finite() {
            options.temperature.clamp(0.0, 2.0)
        } else {
            0.3
        };
        options.max_output_tokens = options
            .max_output_tokens
            .clamp(Self::MIN_OUTPUT_TOKENS, Self::MAX_OUTPUT_TOKENS);
        options.language = options.language.trim().to_string();
        options
    }
}

impl Default for AiMessageOptions {
    fn default() -> Self {
        Self {
            language: String::new(),
            emoji: CommitEmoji::None,
            body: CommitBody::Detailed,
            subject_limit: 72,
            scope: CommitScope::Auto,
            custom_instructions: String::new(),
            style_examples: 10,
            temperature: 0.3,
            max_output_tokens: 4096,
        }
    }
}

impl fmt::Display for AiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Deserialize a provider id leniently: an unknown value falls back to the
/// default rather than failing the whole settings file. [`init`] surfaces the
/// unknown value through `load_warnings` so the fallback is never silent.
fn deserialize_ai_provider<'de, D>(deserializer: D) -> std::result::Result<AiProvider, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(AiProvider::from_id(&raw).unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiSettings {
    #[serde(
        default = "default_ai_provider",
        deserialize_with = "deserialize_ai_provider"
    )]
    pub provider: AiProvider,
    #[serde(rename = "api_key", default, skip_serializing)]
    pub legacy_api_key: Option<String>,
    /// The provider `legacy_api_key` is for, recorded when it could not be
    /// moved to the keychain, so switching provider meanwhile cannot send it
    /// to another vendor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_api_key_provider: Option<AiProvider>,
    /// Whether the *active* provider holds a key. Derived from
    /// `has_api_key_for`; retained so existing readers keep working.
    #[serde(default)]
    pub has_api_key: bool,
    /// Which providers hold a key in the OS keychain. Flags only — never the
    /// secret itself.
    #[serde(default)]
    pub has_api_key_for: BTreeMap<String, bool>,
    #[serde(default = "default_ai_model")]
    pub model: String,
    /// Per-provider model pin, keyed by provider id. Preserves the user's
    /// choice per provider instead of resetting it on every provider switch.
    #[serde(default)]
    pub models_by_provider: BTreeMap<String, String>,
    /// The single override every OpenAI-compatible provider used to share.
    /// Read from old files only; [`AiSettings::adopt_legacy_base_url`] moves
    /// it to the active provider's entry in `endpoints`.
    #[serde(rename = "base_url_override", default, skip_serializing)]
    pub legacy_base_url_override: String,
    /// Per-provider endpoint, keyed by provider id. Only OpenAI-compatible
    /// providers honour one.
    #[serde(default)]
    pub endpoints: BTreeMap<String, AiEndpoint>,
    /// Unix seconds at which a key was last verified against its endpoint,
    /// keyed by [`AiSettings::verification_key`]. A stored key is only "key
    /// saved" until a test or a successful request proves it.
    #[serde(default)]
    pub verified_at: BTreeMap<String, i64>,
    #[serde(default)]
    pub message: AiMessageOptions,
    /// Send `HTTP-Referer`/`X-Title` to OpenRouter for leaderboard attribution.
    #[serde(default = "default_openrouter_attribution")]
    pub openrouter_attribution: bool,
    #[serde(default = "default_commit_style")]
    pub commit_style: String,
    #[serde(default = "default_ai_enabled")]
    pub enabled: bool,
    #[serde(default = "default_inject_project_context")]
    pub inject_project_context: bool,
    #[serde(default = "default_use_tools")]
    pub use_tools: bool,
}

impl AiSettings {
    /// The key an older version left in the settings file, if it is for
    /// `provider`.
    fn legacy_key_for(&self, provider: AiProvider) -> Option<&str> {
        let owner = self.legacy_api_key_provider.unwrap_or(self.provider);
        self.legacy_api_key.as_deref().filter(|_| owner == provider)
    }

    /// Where `provider`'s requests go. A provider that is not OpenAI
    /// compatible always gets the empty endpoint, whatever the file says.
    pub fn endpoint_for(&self, provider: AiProvider) -> AiEndpoint {
        if !provider.is_openai_compatible() {
            return AiEndpoint::default();
        }
        self.endpoints
            .get(provider.id())
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_endpoint_for(&mut self, provider: AiProvider, endpoint: AiEndpoint) {
        if endpoint == AiEndpoint::default() {
            self.endpoints.remove(provider.id());
        } else {
            self.endpoints.insert(provider.id().to_string(), endpoint);
        }
    }

    /// Move the old shared override onto the provider that was active when
    /// it was written, which is the one it was set up for. Returns whether
    /// anything moved.
    pub fn adopt_legacy_base_url(&mut self) -> bool {
        let legacy = std::mem::take(&mut self.legacy_base_url_override);
        let legacy = legacy.trim();
        if legacy.is_empty() {
            return false;
        }
        let provider = self.provider;
        if provider.is_openai_compatible() && self.endpoint_for(provider).base_url.is_empty() {
            let mut endpoint = self.endpoint_for(provider);
            endpoint.base_url = legacy.to_string();
            self.set_endpoint_for(provider, endpoint);
        }
        true
    }

    /// What a verification of `provider` vouches for: the provider and the
    /// endpoint it was made against.
    pub fn verification_key(&self, provider: AiProvider) -> String {
        format!(
            "{}|{}",
            provider.id(),
            self.endpoint_for(provider).base_url.trim()
        )
    }

    /// When `provider`'s key was last verified against its current endpoint.
    pub fn verified_at_for(&self, provider: AiProvider) -> Option<i64> {
        self.verified_at
            .get(&self.verification_key(provider))
            .copied()
    }

    pub fn mark_verified(&mut self, provider: AiProvider, unix_seconds: i64) {
        let key = self.verification_key(provider);
        self.verified_at.insert(key, unix_seconds);
    }

    /// Forget every verification of `provider`, for any endpoint.
    pub fn clear_verified(&mut self, provider: AiProvider) {
        let prefix = format!("{}|", provider.id());
        self.verified_at.retain(|key, _| !key.starts_with(&prefix));
    }

    /// The model pinned for `provider`, falling back to that provider's GA
    /// default. Never returns another provider's model.
    pub fn model_for(&self, provider: AiProvider) -> String {
        if provider == self.provider && !self.model.trim().is_empty() {
            return self.model.clone();
        }
        self.models_by_provider
            .get(provider.id())
            .filter(|model| !model.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| provider.default_model().to_string())
    }

    /// Whether `provider` has a key in the keychain, according to the persisted
    /// flags. Does not touch the keychain.
    pub fn has_key_for(&self, provider: AiProvider) -> bool {
        self.has_api_key_for
            .get(provider.id())
            .copied()
            .unwrap_or(false)
    }

    /// Record whether `provider` holds a key, keeping the active-provider
    /// mirror `has_api_key` in step.
    pub fn set_has_key_for(&mut self, provider: AiProvider, has_key: bool) {
        self.has_api_key_for
            .insert(provider.id().to_string(), has_key);
        if provider == self.provider {
            self.has_api_key = has_key;
        }
    }

    /// Point the active provider at `provider`, remembering the model the
    /// previous provider used so switching back restores it.
    pub fn set_active_provider(&mut self, provider: AiProvider) {
        let previous = self.provider;
        if !self.model.trim().is_empty() {
            self.models_by_provider
                .insert(previous.id().to_string(), self.model.clone());
        }
        // Resolve the incoming model *before* reassigning `provider`, so
        // `model_for`'s active-provider shortcut cannot hand back the model the
        // previous provider was using.
        let next_model = self
            .models_by_provider
            .get(provider.id())
            .filter(|model| !model.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| provider.default_model().to_string());
        self.provider = provider;
        self.model = next_model;
        self.has_api_key = self.has_key_for(provider);
    }

    /// Pin `model` for the active provider.
    pub fn set_active_model(&mut self, model: impl Into<String>) {
        let model = model.into();
        self.models_by_provider
            .insert(self.provider.id().to_string(), model.clone());
        self.model = model;
    }
}

fn default_use_tools() -> bool {
    true
}

fn default_ai_enabled() -> bool {
    true
}

fn default_inject_project_context() -> bool {
    true
}

fn default_openrouter_attribution() -> bool {
    true
}

fn default_ai_provider() -> AiProvider {
    AiProvider::Gemini
}

fn default_ai_model() -> String {
    default_ai_provider().default_model().into()
}

fn default_commit_style() -> String {
    "conventional".into()
}

/// How rgitui signs the commits it creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SigningMode {
    /// Never sign, whatever git's config says.
    Off,
    /// Sign exactly when git would: `commit.gpgsign`, in the format
    /// `gpg.format` names, with `user.signingkey`.
    #[default]
    FollowGitConfig,
    /// Always sign with GPG (OpenPGP).
    Gpg,
    /// Always sign with an SSH key.
    Ssh,
}

impl SigningMode {
    pub const ALL: &'static [SigningMode] = &[
        SigningMode::Off,
        SigningMode::FollowGitConfig,
        SigningMode::Gpg,
        SigningMode::Ssh,
    ];
}

/// Git authentication and signing settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitSettings {
    #[serde(rename = "https_token", default, skip_serializing)]
    pub legacy_https_token: Option<String>,
    /// A token saved before tokens belonged to an account. It names no host,
    /// so it is never sent anywhere; the Accounts page offers to move it to
    /// an account or delete it.
    #[serde(default)]
    pub has_https_token: bool,
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    /// The key to sign with, overriding `user.signingkey`: a GPG key id, or an
    /// SSH key's path. Empty means git's own.
    #[serde(default, alias = "gpg_key_id")]
    pub signing_key: Option<String>,
    /// The pre-0.7 "Sign Commits" switch, read only to choose the signing mode
    /// for a settings file written before there was one. It is not written
    /// back, so [`GitSettings::adopt_legacy_signing`] has to record what it
    /// stood for before the file is next saved.
    #[serde(rename = "sign_commits", default, skip_serializing)]
    pub legacy_sign_commits: bool,
    /// `None` in a settings file older than the signing mode; see
    /// [`GitSettings::signing_mode`].
    #[serde(default, rename = "signing_mode")]
    pub stored_signing_mode: Option<SigningMode>,
    /// Commits skip the `pre-commit` and `commit-msg` hooks unless the commit
    /// panel says otherwise, as `git commit --no-verify` does.
    #[serde(default)]
    pub skip_commit_hooks: bool,
    #[serde(default = "default_git_providers")]
    pub providers: Vec<GitProviderSettings>,
}

impl GitSettings {
    /// The signing mode in effect. A file from before there was a mode keeps
    /// signing if its "Sign Commits" switch was on, and otherwise follows
    /// git's config.
    pub fn signing_mode(&self) -> SigningMode {
        self.stored_signing_mode
            .unwrap_or(if self.legacy_sign_commits {
                SigningMode::Gpg
            } else {
                SigningMode::FollowGitConfig
            })
    }

    /// Record the mode a pre-0.7 "Sign Commits" switch stands for as the
    /// stored mode. Returns whether there was one to record.
    ///
    /// The switch is dropped when the file is saved, which happens on every
    /// launch. Left as it was read, the first save wrote neither the switch
    /// nor a mode, and from the second launch on commits that had always been
    /// signed followed git's config instead — unsigned, wherever
    /// `commit.gpgsign` is not set.
    pub fn adopt_legacy_signing(&mut self) -> bool {
        let switched_on = std::mem::take(&mut self.legacy_sign_commits);
        if !switched_on || self.stored_signing_mode.is_some() {
            return false;
        }
        self.stored_signing_mode = Some(SigningMode::Gpg);
        true
    }
}

/// What kind of credential an account's token is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenKind {
    /// Issued to rgitui by the browser sign-in.
    OAuth,
    /// A classic personal access token, scoped by `X-OAuth-Scopes`.
    ClassicPat,
    /// A fine-grained personal access token, scoped per repository.
    FineGrainedPat,
    /// A token from a forge that does not say what it is.
    Other,
}

/// What the forge said about an account's token the last time it was
/// checked. The token itself stays in the keychain.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedAccount {
    pub login: String,
    /// The forge's numeric user id, which GitHub's noreply address carries.
    #[serde(default)]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    pub token_kind: TokenKind,
    /// The OAuth scopes the token carries, or `None` when the forge does not
    /// report them (fine-grained tokens are scoped per repository instead).
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    pub verified_at: DateTime<Utc>,
}

/// A provider-specific HTTPS auth entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitProviderSettings {
    pub id: String,
    #[serde(default = "default_git_provider_kind")]
    pub kind: String,
    pub display_name: String,
    pub host: String,
    #[serde(default)]
    pub username: String,
    #[serde(rename = "token", default, skip_serializing)]
    pub legacy_token: Option<String>,
    #[serde(default)]
    pub has_token: bool,
    #[serde(default)]
    pub use_for_https: bool,
    /// Who the token belongs to, as the forge last confirmed.
    #[serde(default)]
    pub verified: Option<VerifiedAccount>,
}

#[derive(Debug, Clone, Default)]
pub struct AuthRuntimeState {
    /// Resolved AI keys, keyed by provider id. One slot per provider so a
    /// provider switch cannot transmit the previous provider's credential.
    pub ai_api_keys: BTreeMap<String, String>,
    pub git: GitAuthRuntime,
}

#[derive(Debug, Clone, Default)]
pub struct GitAuthRuntime {
    pub ssh_key_path: Option<PathBuf>,
    pub signing_mode: SigningMode,
    pub signing_key: Option<String>,
    pub skip_commit_hooks: bool,
    pub providers: Vec<GitProviderRuntime>,
}

#[derive(Debug, Clone, Default)]
pub struct GitProviderRuntime {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    pub host: String,
    pub username: String,
    /// The account's login as last verified, so a remote URL naming a user
    /// (`https://alice@github.com/...`) picks that user's account.
    pub login: Option<String>,
    pub token: Option<String>,
    pub use_for_https: bool,
}

impl Default for GitSettings {
    fn default() -> Self {
        Self {
            legacy_https_token: None,
            has_https_token: false,
            ssh_key_path: None,
            signing_key: None,
            legacy_sign_commits: false,
            stored_signing_mode: None,
            skip_commit_hooks: false,
            providers: default_git_providers(),
        }
    }
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            provider: default_ai_provider(),
            legacy_api_key: None,
            legacy_api_key_provider: None,
            has_api_key: false,
            has_api_key_for: BTreeMap::new(),
            model: default_ai_model(),
            models_by_provider: BTreeMap::new(),
            legacy_base_url_override: String::new(),
            endpoints: BTreeMap::new(),
            verified_at: BTreeMap::new(),
            message: AiMessageOptions::default(),
            openrouter_attribution: default_openrouter_attribution(),
            commit_style: default_commit_style(),
            enabled: true,
            inject_project_context: default_inject_project_context(),
            use_tools: default_use_tools(),
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: default_settings_version(),
            theme: default_theme(),
            language: default_language(),
            ui_font: String::new(),
            code_font: String::new(),
            code_font_size: default_code_font_size(),
            code_font_ligatures: false,
            light_theme: String::new(),
            dark_theme: String::new(),
            accent_color: String::new(),
            ai: AiSettings::default(),
            git: GitSettings::default(),
            recent_repos: Vec::new(),
            max_recent_repos: default_max_recent(),
            last_workspace: Vec::new(),
            layout: LayoutSettings::default(),
            workspaces: Vec::new(),
            active_workspace_id: None,
            clean_exit: true, // First run is considered clean
            compactness: Compactness::default(),
            appearance_mode: default_appearance_mode(),
            terminal_command: String::new(),
            editor_command: String::new(),
            font_size: default_font_size(),
            diff: DiffSettings::default(),
            legacy_show_line_numbers_in_diff: None,
            legacy_diff_view_mode: None,
            legacy_diff_wrap_lines: None,
            graph_style: GraphStyle::default(),
            graph_node_style: GraphNodeStyle::default(),
            show_subject_column: default_show_subject_column(),
            graph_display: GraphDisplaySettings::default(),
            author_column_width: default_author_column_width(),
            date_column_width: default_date_column_width(),
            graph_column_max_width: default_graph_column_max_width(),
            auto_fetch_interval: AutoFetchInterval::default(),
            pull_local_changes: PullLocalChanges::default(),
            pull_diverged: PullDiverged::default(),
            confirm_destructive_operations: default_confirm_destructive(),
            auto_check_updates: default_auto_check_updates(),
            fetch_avatars: default_fetch_avatars(),
            load_third_party_images: false,
            last_update_check_at: None,
            commit_limit: default_commit_limit(),
            watch_all_worktrees: false,
            agent_patterns: Vec::new(),
            show_change_line_stats: false,
            reduce_motion: false,
            settings_window_bounds: None,
            main_window: None,
            settings_window_page: None,
        }
    }
}

impl AppSettings {
    /// Move the diff settings a file from an older version kept at the top
    /// level into [`AppSettings::diff`]. Returns whether there were any.
    pub fn adopt_legacy_diff_settings(&mut self) -> bool {
        let mut adopted = false;
        if let Some(show) = self.legacy_show_line_numbers_in_diff.take() {
            self.diff.show_line_numbers = show;
            adopted = true;
        }
        if let Some(mode) = self.legacy_diff_view_mode.take() {
            self.diff.view_mode = mode;
            adopted = true;
        }
        if let Some(wrap) = self.legacy_diff_wrap_lines.take() {
            self.diff.wrap_lines = wrap;
            adopted = true;
        }
        adopted
    }
}

/// Global settings state.
pub struct SettingsState {
    pub settings: AppSettings,
    config_path: PathBuf,
    load_warnings: Vec<LoadWarning>,
    /// The settings as this process last read or wrote them, so a save can
    /// tell its own changes from another instance's. Held by the writer
    /// thread while it writes.
    saved: Arc<Mutex<serde_json::Value>>,
    instance: InstanceLock,
    /// Credentials as last read from or written to the keychain.
    secrets: SecretCache,
    keychain: Arc<dyn SecretStore>,
}

impl Global for SettingsState {}

impl SettingsState {
    /// Reads the settings at `config_path` and brings them up to this
    /// version. A file that is not JSON is set aside; anything else that
    /// cannot be used is left in the file, and named in a warning.
    fn load(config_path: PathBuf, keychain: Arc<dyn SecretStore>) -> Self {
        let mut load_warnings = Vec::new();
        let settings = match store::read_file(&config_path) {
            StoredFile::Missing => AppSettings::default(),
            StoredFile::Settings(stored) => {
                let (settings, invalid) = store::parse_settings(&stored);
                if !invalid.is_empty() {
                    load_warnings.push(LoadWarning::InvalidValues(invalid));
                }
                // The provider falls back rather than failing, so only the
                // raw value tells that it did.
                if let Some(value) = raw_ai_provider(&stored) {
                    if AiProvider::from_id(value).is_none() {
                        load_warnings.push(LoadWarning::UnknownAiProvider {
                            value: value.to_string(),
                            using: settings.ai.provider.display_name(),
                        });
                    }
                }
                settings
            }
            StoredFile::Corrupt => {
                let backup = store::set_aside_corrupt_file(&config_path)
                    .inspect_err(|error| log::warn!("Could not back up the settings: {error}"))
                    .ok();
                load_warnings.push(LoadWarning::Corrupt { backup });
                AppSettings::default()
            }
            StoredFile::Unreadable(error) => {
                load_warnings.push(LoadWarning::Unreadable {
                    path: config_path.clone(),
                    error: error.to_string(),
                });
                AppSettings::default()
            }
        };

        let mut state = Self {
            saved: Arc::new(Mutex::new(store::to_json(&settings).unwrap_or_default())),
            instance: InstanceLock::acquire(&config_path),
            settings,
            config_path,
            load_warnings,
            secrets: SecretCache::default(),
            keychain,
        };
        state.migrate_settings();
        state.migrate_legacy_workspace_data();
        if let Err(error) = state.migrate_legacy_secrets() {
            state
                .load_warnings
                .push(LoadWarning::SecretsLeftInFile(error));
        }
        state
    }

    /// Default settings that touch neither the user's file nor their
    /// keychain, for tests.
    fn for_tests(keychain: MemoryStore) -> Self {
        Self {
            settings: AppSettings::default(),
            config_path: std::env::temp_dir().join("rgitui-test-settings.json"),
            load_warnings: Vec::new(),
            saved: Arc::default(),
            instance: InstanceLock::assumed(),
            secrets: SecretCache::default(),
            keychain: Arc::new(keychain),
        }
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut AppSettings {
        &mut self.settings
    }

    /// What went wrong loading the settings, once.
    pub fn take_warnings(&mut self) -> Vec<LoadWarning> {
        std::mem::take(&mut self.load_warnings)
    }

    /// The most recently persisted bounds for the standalone Settings window,
    /// or `None` if the user has never moved/resized it.
    pub fn settings_window_bounds(&self) -> Option<SavedWindowBounds> {
        self.settings.settings_window_bounds
    }

    /// Update the persisted Settings window bounds. Caller is responsible for
    /// invoking [`SettingsState::save`] afterwards if write-through is desired.
    pub fn set_settings_window_bounds(&mut self, bounds: Option<SavedWindowBounds>) {
        self.settings.settings_window_bounds = bounds;
    }

    /// The main window's placement when the app last ran.
    pub fn main_window(&self) -> Option<SavedMainWindow> {
        self.settings.main_window
    }

    /// Records the main window's placement in memory; it reaches disk with the
    /// next save, at the latest when the app quits.
    pub fn set_main_window(&mut self, placement: SavedMainWindow) {
        self.settings.main_window = Some(placement);
    }

    /// Persist the current settings to disk, leaving alone what this process
    /// has not changed: another instance may have (see [`store`]).
    ///
    /// A copy of the settings is taken on the calling thread, so the write
    /// reflects the state at the moment of the call, then handed to a single
    /// dedicated writer thread that serializes and writes it. Because that
    /// thread drains its queue in FIFO order, the on-disk file always reflects
    /// the most recent `save`, eliminating the race where two concurrent
    /// writers could land in the wrong order. A serialization failure is
    /// logged by the writer.
    ///
    /// Also brings the auth runtime in line with the non-secret settings it
    /// carries (SSH key, signing, providers). Secrets come from memory: the
    /// keychain is read only at startup and written only by the setters that
    /// change a credential, never here.
    pub fn save(&self) -> Result<()> {
        self.sync_auth_runtime();
        sync_change_line_stats(&self.settings);
        enqueue_write(WriteRequest {
            config_path: self.config_path.clone(),
            settings: Box::new(self.settings.clone()),
            saved: self.saved.clone(),
            ack: None,
        });
        Ok(())
    }

    /// Persist the current settings to disk and block until the write has
    /// completed (or failed). Use this on shutdown paths so the final state is
    /// guaranteed to reach disk before the process exits, rather than racing a
    /// detached writer thread that may be killed mid-write.
    pub fn save_blocking(&self) -> Result<()> {
        self.sync_auth_runtime();
        let (ack_tx, ack_rx) = sync_channel::<()>(1);
        enqueue_write(WriteRequest {
            config_path: self.config_path.clone(),
            settings: Box::new(self.settings.clone()),
            saved: self.saved.clone(),
            ack: Some(ack_tx),
        });
        // The writer always sends the ack, even on write failure, so this only
        // blocks until the queued write (and every write enqueued before it)
        // has drained. A dropped sender (writer thread gone) also unblocks us.
        let _ = ack_rx.recv();
        Ok(())
    }

    pub fn set_last_workspace(&mut self, repos: Vec<PathBuf>) {
        self.settings.last_workspace = dedup_paths(repos);
    }

    /// Record that an update check just completed.
    pub fn mark_update_check_completed(&mut self) {
        self.settings.last_update_check_at = Some(Utc::now());
        if let Err(error) = self.save() {
            log::warn!("Failed to persist update-check timestamp: {}", error);
        }
    }

    pub fn add_recent_repo(&mut self, path: PathBuf) {
        self.settings.recent_repos.retain(|p| p != &path);
        self.settings.recent_repos.insert(0, path);
        self.set_max_recent_repos(self.settings.max_recent_repos);
    }

    /// Records the repositories open in the window, with the one in front
    /// first among the recent ones.
    pub fn add_open_repos(&mut self, repos: &[PathBuf], active: usize) {
        for repo in repos.iter().rev() {
            self.add_recent_repo(repo.clone());
        }
        if let Some(repo) = repos.get(active) {
            self.add_recent_repo(repo.clone());
        }
    }

    /// How many recent repositories are kept. Those beyond it are forgotten.
    pub fn set_max_recent_repos(&mut self, max: usize) {
        self.settings.max_recent_repos = max;
        self.settings.recent_repos.truncate(max);
    }

    /// Drops `path` from the recent repositories.
    pub fn remove_recent_repo(&mut self, path: &Path) -> bool {
        let before = self.settings.recent_repos.len();
        self.settings.recent_repos.retain(|p| p != path);
        self.settings.recent_repos.len() != before
    }

    /// Puts `replacement` where `old` was in the recent repositories, for a
    /// repository that moved on disk.
    pub fn replace_recent_repo(&mut self, old: &Path, replacement: PathBuf) {
        self.settings.recent_repos.retain(|p| p != &replacement);
        match self.settings.recent_repos.iter().position(|p| p == old) {
            Some(index) => self.settings.recent_repos[index] = replacement,
            None => self.settings.recent_repos.insert(0, replacement),
        }
    }

    pub fn recent_workspaces(&self, limit: usize) -> Vec<StoredWorkspace> {
        let mut workspaces = self.settings.workspaces.clone();
        workspaces.sort_by_key(|w| std::cmp::Reverse(w.last_opened_at));
        if limit > 0 {
            workspaces.truncate(limit);
        }
        workspaces
    }

    /// Every saved workspace in the order they are listed: pinned first, then
    /// the most recently opened.
    pub fn listed_workspaces(&self) -> Vec<StoredWorkspace> {
        let mut workspaces = self.settings.workspaces.clone();
        workspaces.sort_by_key(|w| (!w.pinned, std::cmp::Reverse(w.last_opened_at)));
        workspaces
    }

    /// The workspace "Restore Last" reopens: the active one, or else the one
    /// opened most recently.
    pub fn most_recent_workspace(&self) -> Option<&StoredWorkspace> {
        self.active_workspace().or_else(|| {
            self.settings
                .workspaces
                .iter()
                .filter(|workspace| !workspace.repos.is_empty())
                .max_by_key(|workspace| workspace.last_opened_at)
        })
    }

    /// Gives workspace `id` the name `name`, which from then on stays as set.
    /// A blank name is refused.
    pub fn rename_workspace(&mut self, id: &str, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        match self.workspace_mut(id) {
            Some(workspace) => {
                workspace.name = name.to_string();
                workspace.named_by_user = true;
                true
            }
            None => false,
        }
    }

    /// Removes workspace `id`. Deleting the active workspace leaves none active.
    pub fn delete_workspace(&mut self, id: &str) -> bool {
        let before = self.settings.workspaces.len();
        self.settings
            .workspaces
            .retain(|workspace| workspace.id != id);
        if self.settings.active_workspace_id.as_deref() == Some(id) {
            self.clear_active_workspace();
        }
        self.settings.workspaces.len() != before
    }

    /// Copies workspace `id` under the name `name`, returning the copy's id.
    /// The copy is not pinned and keeps its name.
    pub fn duplicate_workspace(&mut self, id: &str, name: &str) -> Option<String> {
        let source = self.workspace(id)?.clone();
        let now = Utc::now();
        let copy = StoredWorkspace {
            id: Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            pinned: false,
            named_by_user: true,
            created_at: now,
            last_opened_at: now,
            ..source
        };
        let copy_id = copy.id.clone();
        self.settings.workspaces.push(copy);
        Some(copy_id)
    }

    pub fn set_workspace_pinned(&mut self, id: &str, pinned: bool) -> bool {
        match self.workspace_mut(id) {
            Some(workspace) => {
                workspace.pinned = pinned;
                true
            }
            None => false,
        }
    }

    /// Creates an empty workspace named `name`, makes it the active one and
    /// returns its id. Repositories opened from here on are saved to it.
    pub fn create_workspace(&mut self, name: &str, layout: LayoutSettings) -> String {
        let now = Utc::now();
        let workspace = StoredWorkspace {
            id: Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            repos: Vec::new(),
            active_repo_index: 0,
            layout,
            created_at: now,
            last_opened_at: now,
            pinned: false,
            named_by_user: true,
        };
        let id = workspace.id.clone();
        self.settings.workspaces.push(workspace);
        self.settings.active_workspace_id = Some(id.clone());
        self.settings.last_workspace.clear();
        id
    }

    fn workspace_mut(&mut self, id: &str) -> Option<&mut StoredWorkspace> {
        self.settings
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
    }

    pub fn active_workspace(&self) -> Option<&StoredWorkspace> {
        let active_id = self.settings.active_workspace_id.as_ref()?;
        self.settings
            .workspaces
            .iter()
            .find(|ws| &ws.id == active_id)
    }

    pub fn workspace(&self, id: &str) -> Option<&StoredWorkspace> {
        self.settings.workspaces.iter().find(|ws| ws.id == id)
    }

    pub fn clear_active_workspace(&mut self) {
        self.settings.active_workspace_id = None;
        self.settings.last_workspace.clear();
    }

    /// Mark that the app is exiting cleanly (user-initiated close). The flag
    /// is about the first instance running; another leaves it alone.
    pub fn mark_clean_exit(&mut self) {
        if self.instance.is_first() {
            self.settings.clean_exit = true;
        }
        let _ = self.save_blocking();
    }

    /// Mark that the app is starting up (clear the clean exit flag).
    /// Returns whether the previous session ended cleanly. While another
    /// instance runs, its flag says nothing about a crash.
    pub fn mark_startup(&mut self) -> bool {
        let was_clean = self.settings.clean_exit || !self.instance.is_first();
        self.settings.clean_exit = false;
        let _ = self.save();
        was_clean
    }

    /// Check if the last session ended cleanly without modifying state.
    pub fn was_clean_exit(&self) -> bool {
        self.settings.clean_exit
    }

    /// Records the panel layout, both as the default for new windows and on the
    /// saved workspace `workspace_id`.
    ///
    /// A launch that restores a saved workspace takes the layout from that
    /// workspace, not the default, so updating only the default would lose a
    /// resize whenever the app was closed without the tabs changing since.
    pub fn set_layout(&mut self, workspace_id: Option<&str>, layout: LayoutSettings) {
        if let Some(workspace) = workspace_id.and_then(|id| {
            self.settings
                .workspaces
                .iter_mut()
                .find(|workspace| workspace.id == id)
        }) {
            workspace.layout = layout.clone();
        }
        self.settings.layout = layout;
    }

    /// Records that `repo` is the one in front in workspace `workspace_id`.
    pub fn set_active_repo(&mut self, workspace_id: &str, repo: &Path) {
        if let Some(workspace) = self
            .settings
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == workspace_id)
        {
            if let Some(index) = workspace.repos.iter().position(|path| path == repo) {
                workspace.active_repo_index = index;
            }
        }
    }

    pub fn save_workspace_snapshot(
        &mut self,
        workspace_id: Option<&str>,
        repos: Vec<PathBuf>,
        active_repo_index: usize,
        layout: LayoutSettings,
    ) -> Option<String> {
        let repos = dedup_paths(repos);
        if repos.is_empty() {
            self.clear_active_workspace();
            return None;
        }

        let now = Utc::now();
        let existing_index = workspace_id
            .and_then(|id| self.settings.workspaces.iter().position(|ws| ws.id == id))
            .or_else(|| {
                self.settings
                    .workspaces
                    .iter()
                    .position(|ws| ws.repos == repos)
            });

        let active_repo_index = active_repo_index.min(repos.len().saturating_sub(1));
        let id = if let Some(index) = existing_index {
            let workspace = &mut self.settings.workspaces[index];
            if !workspace.named_by_user {
                workspace.name = workspace_name_from_repos(&repos);
            }
            workspace.repos = repos.clone();
            workspace.active_repo_index = active_repo_index;
            workspace.layout = layout.clone();
            workspace.last_opened_at = now;
            workspace.id.clone()
        } else {
            let workspace = StoredWorkspace {
                id: Uuid::new_v4().to_string(),
                name: workspace_name_from_repos(&repos),
                repos: repos.clone(),
                active_repo_index,
                layout,
                created_at: now,
                last_opened_at: now,
                pinned: false,
                named_by_user: false,
            };
            let id = workspace.id.clone();
            self.settings.workspaces.push(workspace);
            id
        };

        self.settings.active_workspace_id = Some(id.clone());
        self.settings.last_workspace = repos;
        self.prune_workspaces(MAX_AUTO_NAMED_WORKSPACES);
        Some(id)
    }

    /// Forgets the oldest workspaces that were named after their repositories
    /// and never pinned, beyond the `keep` most recent. Named, pinned and the
    /// active workspace are never removed.
    pub fn prune_workspaces(&mut self, keep: usize) {
        let active = self.settings.active_workspace_id.clone();
        let auto_named = |w: &StoredWorkspace| !w.pinned && !w.named_by_user;
        // An auto-named active workspace is one of the `keep`, kept first.
        let active_is_auto_named = self.active_workspace().is_some_and(auto_named);
        let keep = keep.saturating_sub(usize::from(active_is_auto_named));
        let mut prunable: Vec<(DateTime<Utc>, String)> = self
            .settings
            .workspaces
            .iter()
            .filter(|w| auto_named(w) && Some(&w.id) != active.as_ref())
            .map(|w| (w.last_opened_at, w.id.clone()))
            .collect();
        if prunable.len() <= keep {
            return;
        }
        prunable.sort_by_key(|(opened, _)| std::cmp::Reverse(*opened));
        let dropped: HashSet<String> = prunable
            .split_off(keep)
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        self.settings
            .workspaces
            .retain(|workspace| !dropped.contains(&workspace.id));
    }

    pub fn activate_workspace(&mut self, workspace_id: &str) -> bool {
        if let Some(workspace) = self
            .settings
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == workspace_id)
        {
            workspace.last_opened_at = Utc::now();
            self.settings.active_workspace_id = Some(workspace.id.clone());
            self.settings.last_workspace = workspace.repos.clone();
            true
        } else {
            false
        }
    }

    pub fn migrate_legacy_workspace_data(&mut self) {
        self.settings.recent_repos = dedup_paths(self.settings.recent_repos.clone());
        self.settings.last_workspace = dedup_paths(self.settings.last_workspace.clone());

        if self.settings.workspaces.is_empty() && !self.settings.last_workspace.is_empty() {
            let now = Utc::now();
            let workspace = StoredWorkspace {
                id: Uuid::new_v4().to_string(),
                name: workspace_name_from_repos(&self.settings.last_workspace),
                repos: self.settings.last_workspace.clone(),
                active_repo_index: 0,
                layout: self.settings.layout.clone(),
                created_at: now,
                last_opened_at: now,
                pinned: false,
                named_by_user: false,
            };
            self.settings.active_workspace_id = Some(workspace.id.clone());
            self.settings.workspaces.push(workspace);
        }

        if let Some(active_id) = self.settings.active_workspace_id.clone() {
            if !self
                .settings
                .workspaces
                .iter()
                .any(|workspace| workspace.id == active_id)
            {
                self.settings.active_workspace_id = self
                    .settings
                    .workspaces
                    .iter()
                    .max_by_key(|workspace| workspace.last_opened_at)
                    .map(|workspace| workspace.id.clone());
            }
        }
    }

    /// Run version-based migrations. Returns true if any migration was applied.
    pub fn migrate_settings(&mut self) -> bool {
        let mut migrated = self.settings.ai.adopt_legacy_base_url();
        migrated |= self.settings.adopt_legacy_diff_settings();
        migrated |= self.settings.git.adopt_legacy_signing();
        let original_version = self.settings.version;

        // Migration 0 -> 1: Settings without version field (serde default)
        // No action needed - serde defaults handle this
        if self.settings.version == 0 {
            self.settings.version = 1;
            migrated = true;
            log::info!("Migrated settings from version 0 to 1");
        }

        // Migration 1 -> 2: Add graph column width settings
        if self.settings.version == 1 {
            self.settings.author_column_width = default_author_column_width();
            self.settings.date_column_width = default_date_column_width();
            self.settings.version = 2;
            migrated = true;
            log::info!("Migrated settings from version 1 to 2");
        }

        // Migration 2 -> 3: AI keys became per-provider, and the shipped
        // default model was a retired id absent from the picker. Remap the
        // known-dead ids to their successors rather than leaving a pin that
        // renders as no selection at all and 404s when used.
        if self.settings.version == 2 {
            if let Some(successor) = retired_model_successor(&self.settings.ai.model) {
                log::info!(
                    "Remapping retired AI model '{}' to '{}'",
                    self.settings.ai.model,
                    successor
                );
                self.settings.ai.model = successor.to_string();
            }
            self.settings.version = 3;
            migrated = true;
            log::info!("Migrated settings from version 2 to 3");
        }

        // Ensure version is current
        if self.settings.version < CURRENT_SETTINGS_VERSION {
            self.settings.version = CURRENT_SETTINGS_VERSION;
            migrated = true;
            log::info!(
                "Updated settings version from {} to {}",
                original_version,
                CURRENT_SETTINGS_VERSION
            );
        }

        migrated
    }

    /// The API key for the active AI provider.
    pub fn ai_api_key(&self) -> Option<String> {
        self.ai_api_key_for(self.settings.ai.provider)
    }

    /// The API key stored for a specific provider, materialized only for the
    /// caller that asked for it.
    pub fn ai_api_key_for(&self, provider: AiProvider) -> Option<String> {
        with_auth_runtime(|runtime| runtime.ai_api_keys.get(provider.id()).cloned())
    }

    /// Whether the active provider has a key, without cloning any secret.
    ///
    /// Render paths must use this rather than `ai_api_key().is_some()`, which
    /// deep-clones every credential the app holds on every frame.
    pub fn has_ai_api_key(&self) -> bool {
        self.has_ai_api_key_for(self.settings.ai.provider)
    }

    /// Whether `provider` has a key, without cloning any secret.
    pub fn has_ai_api_key_for(&self, provider: AiProvider) -> bool {
        let ai = &self.settings.ai;
        ai.has_key_for(provider) || ai.legacy_key_for(provider).is_some()
    }

    /// The token saved without a host (see [`GitSettings::has_https_token`]),
    /// for the Accounts page to move to an account. Never sent to a remote.
    pub fn unscoped_https_token(&self) -> Option<String> {
        resolve_git_https_token(&self.settings.git, &self.secrets)
    }

    pub fn provider_token(&self, provider_id: &str) -> Option<String> {
        current_auth_runtime()
            .git
            .providers
            .into_iter()
            .find(|provider| provider.id == provider_id)
            .and_then(|provider| provider.token)
    }

    /// Store (or clear) the API key for the active provider.
    pub fn set_ai_api_key(&mut self, value: Option<&str>) -> Result<(), SecretError> {
        self.set_ai_api_key_for(self.settings.ai.provider, value)
    }

    /// Store (or clear) the API key for a specific provider.
    ///
    /// The keychain write happens *before* any settings mutation, so a failed
    /// write leaves the recorded flags and the resolved runtime key agreeing
    /// with what is actually in the keychain.
    pub fn set_ai_api_key_for(
        &mut self,
        provider: AiProvider,
        value: Option<&str>,
    ) -> Result<(), SecretError> {
        let has_key = self.store_secret(&ai_provider_account(provider.id()), value)?;
        if self.settings.ai.legacy_key_for(provider).is_some() {
            self.settings.ai.legacy_api_key = None;
            self.settings.ai.legacy_api_key_provider = None;
        }
        self.settings.ai.set_has_key_for(provider, has_key);
        self.sync_auth_runtime();
        Ok(())
    }

    pub fn set_git_https_token(&mut self, value: Option<&str>) -> Result<(), SecretError> {
        self.settings.git.has_https_token = self.store_secret(GIT_DEFAULT_HTTPS_ACCOUNT, value)?;
        self.settings.git.legacy_https_token = None;
        self.sync_auth_runtime();
        Ok(())
    }

    /// Replaces the accounts. The settings change either way; an error means
    /// the token of an account that was removed is still in the keychain.
    pub fn replace_git_providers(
        &mut self,
        providers: Vec<GitProviderSettings>,
    ) -> Result<(), SecretError> {
        let removed_ids: Vec<String> = self
            .settings
            .git
            .providers
            .iter()
            .filter(|existing| !providers.iter().any(|provider| provider.id == existing.id))
            .map(|provider| provider.id.clone())
            .collect();

        self.settings.git.providers = providers;
        let mut failed = Ok(());
        for provider_id in removed_ids {
            let account = git_provider_account(&provider_id);
            if let Err(error) = self.keychain.delete(&account) {
                log::warn!("Failed to delete the secret for '{account}': {error}");
                failed = Err(error);
            }
            self.secrets.record(&account, None);
        }
        self.sync_auth_runtime();
        failed
    }

    pub fn set_git_provider_token(
        &mut self,
        provider_id: &str,
        value: Option<&str>,
    ) -> Result<(), SecretError> {
        // Write the secret unconditionally, keyed by provider id. A provider that
        // was just added in the settings window is not yet present in
        // `self.settings.git.providers` (it only arrives via
        // `replace_git_providers`), so guarding the keyring write on its presence
        // here would silently drop the token on first save.
        let has_token = self.store_secret(&git_provider_account(provider_id), value)?;
        if let Some(provider) = self
            .settings
            .git
            .providers
            .iter_mut()
            .find(|provider| provider.id == provider_id)
        {
            provider.legacy_token = None;
            provider.has_token = has_token;
        }
        self.sync_auth_runtime();
        Ok(())
    }

    /// Writes `value` to the keychain under `account` (or deletes it when
    /// absent or blank) and records the outcome in memory. Returns whether a
    /// secret is now stored. An error means the keychain is as it was.
    fn store_secret(&mut self, account: &str, value: Option<&str>) -> Result<bool, SecretError> {
        let secret = value.filter(|secret| !secret.trim().is_empty());
        match secret {
            Some(secret) => self.keychain.write(account, secret)?,
            None => self.keychain.delete(account)?,
        }
        self.secrets.record(account, secret.map(str::to_string));
        Ok(secret.is_some())
    }

    /// The secret stored for `account`. A keychain that cannot be read counts
    /// as holding none.
    fn read_secret(&self, account: &str) -> Option<String> {
        self.keychain.read(account).unwrap_or_else(|error| {
            log::warn!("Failed to read secret for '{account}': {error}");
            None
        })
    }

    /// Reads from the keychain every credential the current settings can
    /// resolve, replacing what was held in memory.
    fn load_secrets(&mut self) {
        let mut secrets = SecretCache::default();
        for account in secret_accounts(&self.settings) {
            secrets.record(&account, self.read_secret(&account));
        }
        self.secrets = secrets;
    }

    /// Rebuilds the process-wide auth runtime from the settings and the
    /// credentials held in memory. Does not touch the keychain.
    fn sync_auth_runtime(&self) {
        let runtime = build_auth_runtime(&self.settings, &self.secrets);
        *auth_runtime().write().expect(
            "git auth runtime RwLock poisoned - a previous thread panicked while holding the lock",
        ) = runtime;
    }

    /// Moves credentials still held in the settings file into the keychain.
    ///
    /// Each is moved on its own. One that the keychain refuses stays in the
    /// settings, and so in the file, to be tried again at the next start;
    /// the last such error is returned.
    ///
    /// Run once at startup, before [`Self::load_secrets`] reads the keychain
    /// into memory, so its writes need not be recorded there.
    fn migrate_legacy_secrets(&mut self) -> Result<(), SecretError> {
        let mut outcome = Ok(());
        let keychain = self.keychain.clone();
        // Whether `legacy` is in the keychain now, or was already.
        let mut moved = |account: &str, stored: bool, legacy: &str| {
            if stored && matches!(keychain.read(account), Ok(Some(_))) {
                return true;
            }
            if legacy.trim().is_empty() {
                return true;
            }
            match keychain.write(account, legacy) {
                Ok(()) => true,
                Err(error) => {
                    outcome = Err(error);
                    false
                }
            }
        };

        let ai = &mut self.settings.ai;
        if let Some(api_key) = ai.legacy_api_key.take() {
            let owner = ai.legacy_api_key_provider.take().unwrap_or(ai.provider);
            let account = ai_provider_account(owner.id());
            if !moved(&account, ai.has_key_for(owner), &api_key) {
                ai.legacy_api_key = Some(api_key);
                ai.legacy_api_key_provider = Some(owner);
            }
        }

        let git = &mut self.settings.git;
        if let Some(token) = git.legacy_https_token.take() {
            if moved(GIT_DEFAULT_HTTPS_ACCOUNT, git.has_https_token, &token) {
                git.has_https_token |= !token.trim().is_empty();
            } else {
                git.legacy_https_token = Some(token);
            }
        }

        for provider in &mut git.providers {
            if let Some(token) = provider.legacy_token.take() {
                let account = git_provider_account(&provider.id);
                if moved(&account, provider.has_token, &token) {
                    provider.has_token |= !token.trim().is_empty();
                } else {
                    provider.legacy_token = Some(token);
                }
            }
        }

        // Promote the single `ai/default` secret into the slot for whichever
        // provider was active when it was written. `ai/default` is left in
        // place so a downgrade still finds its key; a later save of that
        // provider overwrites the new slot. Idempotent: the promotion is
        // skipped once the per-provider slot exists.
        if self.settings.ai.has_api_key {
            let active = self.settings.ai.provider;
            let account = ai_provider_account(active.id());
            if self.read_secret(&account).is_none() {
                if let Some(key) = self.read_secret(AI_SECRET_ACCOUNT) {
                    match self.keychain.write(&account, &key) {
                        Ok(()) => log::info!(
                            "Promoted the shared AI key into the '{}' provider slot",
                            active.id()
                        ),
                        Err(error) => log::warn!("Failed to promote the shared AI key: {error}"),
                    }
                }
            }
        }

        // Re-derive the per-provider flags from what the keychain actually
        // holds. A flag that says "connected" for a provider with no key is
        // exactly the false-connected state the per-provider split fixes.
        for provider in AiProvider::ALL {
            let present = self
                .read_secret(&ai_provider_account(provider.id()))
                .is_some();
            if self.settings.ai.has_key_for(*provider) != present {
                self.settings.ai.set_has_key_for(*provider, present);
            }
        }

        outcome
    }
}

/// Where settings, the keymap, themes and cached avatars live.
pub fn config_dir() -> PathBuf {
    state_root().config.clone()
}

/// Where regenerable caches live — history, and anything else that is an
/// optimisation rather than user data.
pub fn cache_dir() -> PathBuf {
    state_root().cache.clone()
}

/// The two directories rgitui persists to, resolved once per process.
struct StateRoot {
    config: PathBuf,
    cache: PathBuf,
}

static STATE_ROOT: OnceLock<StateRoot> = OnceLock::new();

fn state_root() -> &'static StateRoot {
    STATE_ROOT.get_or_init(|| StateRoot {
        config: dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rgitui"),
        cache: dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rgitui"),
    })
}

/// Points config and cache at `root` instead of the user's real directories.
///
/// This exists for measurement. A benchmark that reads and writes the same
/// settings file and history cache as the installed app is measuring whatever
/// the last run happened to leave behind, and leaves its own corpus in the
/// user's recent-repository list on the way out. Redirecting both to a scratch
/// directory is what makes a run start from a known state and end without a
/// trace of itself.
///
/// Call before anything reads either path — first read wins, and this returns
/// `false` if it lost that race rather than pretending to have taken effect.
#[must_use]
pub fn redirect_state_to(root: &Path) -> bool {
    STATE_ROOT
        .set(StateRoot {
            config: root.join("config"),
            cache: root.join("cache"),
        })
        .is_ok()
}

/// File name of the settings file inside [`config_dir`].
const SETTINGS_FILE_NAME: &str = "settings.json";

/// File name of the user keymap inside [`config_dir`].
const KEYMAP_FILE_NAME: &str = "keymap.json";

/// Path of the settings file.
pub fn settings_path() -> PathBuf {
    config_dir().join(SETTINGS_FILE_NAME)
}

/// Path of the user keymap, alongside the settings file.
pub fn keymap_path() -> PathBuf {
    config_dir().join(KEYMAP_FILE_NAME)
}

/// A single queued settings write. `settings` is copied on the caller's thread
/// so the snapshot reflects state at call time, and serialized on the writer
/// thread; `ack`, when present, is fired once a write at least as recent has
/// been attempted, so a blocking caller can wait.
struct WriteRequest {
    config_path: PathBuf,
    settings: Box<AppSettings>,
    saved: Arc<Mutex<serde_json::Value>>,
    ack: Option<SyncSender<()>>,
}

/// For each queued write to the file at `paths[i]`, whether the write right
/// after it is to the same file and so makes it redundant: that later write
/// carries newer settings and replaces the whole file.
fn superseded_writes(paths: &[&Path]) -> Vec<bool> {
    (0..paths.len())
        .map(|index| paths.get(index + 1) == Some(&paths[index]))
        .collect()
}

/// Writes a batch of queued requests in order, skipping any that the next one
/// replaces. Every ack fires, after the write that covers its request.
fn perform_writes(batch: Vec<WriteRequest>) {
    let paths: Vec<&Path> = batch
        .iter()
        .map(|request| request.config_path.as_path())
        .collect();
    let superseded = superseded_writes(&paths);
    let mut acks = Vec::new();
    for (request, superseded) in batch.into_iter().zip(superseded) {
        acks.extend(request.ack);
        if superseded {
            continue;
        }
        let mut saved = request
            .saved
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store::save(&request.config_path, &request.settings, &mut saved);
        drop(saved);
        // Fire the ack on every path (including write failure) so a
        // `save_blocking` caller never deadlocks on a failed write.
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
    }
}

/// Sender for the dedicated settings writer thread. Wrapped in a `Mutex`
/// because the `Sync`-ness of `Sender` is not guaranteed across toolchains and
/// the sender is shared through a process-wide `OnceLock`.
fn write_sender() -> &'static Mutex<Sender<WriteRequest>> {
    static WRITE_SENDER: OnceLock<Mutex<Sender<WriteRequest>>> = OnceLock::new();
    WRITE_SENDER.get_or_init(|| {
        let (tx, rx) = channel::<WriteRequest>();
        std::thread::Builder::new()
            .name("rgitui-settings-writer".to_string())
            .spawn(move || {
                // A single writer drains the queue in FIFO order, so on-disk
                // state always matches the order saves were requested. Saves
                // that queued up while it was writing are taken together, so a
                // burst of them costs one write rather than one each.
                while let Ok(request) = rx.recv() {
                    let mut batch = vec![request];
                    batch.extend(rx.try_iter());
                    perform_writes(batch);
                }
            })
            .expect("failed to spawn settings writer thread");
        Mutex::new(tx)
    })
}

fn enqueue_write(request: WriteRequest) {
    let sender = write_sender()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if sender.send(request).is_err() {
        log::error!("Settings writer thread is no longer running; write dropped");
    }
}

/// Create `path` and any missing ancestors. On Unix each newly created
/// directory gets mode 0700; pre-existing directories are left untouched.
pub fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut missing = Vec::new();
        let mut current = Some(path);
        while let Some(dir) = current {
            if dir.as_os_str().is_empty() || dir.exists() {
                break;
            }
            missing.push(dir.to_path_buf());
            current = dir.parent();
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        for dir in missing.iter().rev() {
            match builder.create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

/// Make an open file readable by its owner alone, where that is possible.
///
/// Not being able to is no reason to lose what is being saved: a file that
/// belongs to someone else, or one on a filesystem without modes (some network
/// and Windows mounts), refuses the change and is written all the same.
#[cfg(unix)]
pub(crate) fn restrict_to_owner(file: &std::fs::File, path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
        log::debug!(
            "could not restrict {} to its owner: {error}",
            path.display()
        );
    }
}

/// Write `bytes` to `path`, creating the file owner-only (0600) on Unix.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        restrict_to_owner(&file, path);
        file.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

/// Initialize settings. Must be called during app init.
pub fn init(cx: &mut App) {
    let mut state = SettingsState::load(settings_path(), Arc::new(SystemKeyring));
    for warning in &state.load_warnings {
        log::warn!("Loading settings: {warning:?}");
    }

    // The one time the keychain is read: from here on the credentials are
    // held in memory and updated by the setters that change them.
    state.load_secrets();
    state.sync_auth_runtime();
    sync_change_line_stats(state.settings());

    if let Err(error) = state.save() {
        log::warn!("Failed to persist migrated settings: {}", error);
    }
    cx.set_reduce_motion(state.settings().reduce_motion);
    cx.set_global(state);
    follow_reduce_motion(cx);
}

/// Keeps gpui's reduce-motion flag in step with the setting, so changing it
/// in the Settings window takes effect on the next frame without a restart.
fn follow_reduce_motion(cx: &mut App) {
    cx.observe_global::<SettingsState>(|cx| {
        let reduce_motion = cx.global::<SettingsState>().settings().reduce_motion;
        cx.set_reduce_motion(reduce_motion);
    })
    .detach();
}

/// The `ai.provider` string as it appears on disk, before the lenient
/// deserializer has had a chance to substitute a fallback.
fn raw_ai_provider(stored: &serde_json::Value) -> Option<&str> {
    stored.get("ai")?.get("provider")?.as_str()
}

/// Install default settings for a test app.
///
/// Any view that reads `cx.global::<SettingsState>()` in `render` needs this
/// before a headless test window draws it. Unlike [`init`], nothing is read
/// from or written to the user's config directory and the OS keychain is left
/// alone, so tests cannot disturb (or be disturbed by) real user state. The
/// config path points into the temp directory purely so a stray `save()` in a
/// view under test cannot land on the real file.
pub fn init_test(cx: &mut App) {
    cx.set_global(SettingsState::for_tests(MemoryStore::default()));
}

/// [`init_test`] on a system with no keyring: saving any credential fails.
pub fn init_test_without_keyring(cx: &mut App) {
    cx.set_global(SettingsState::for_tests(MemoryStore::failing()));
}

/// Borrow the resolved credentials under the lock and return only what the
/// caller needs.
///
/// Prefer this over [`current_auth_runtime`], which deep-clones every secret
/// the app holds — including ones the caller has no use for — into fresh heap
/// allocations that are dropped without zeroization.
pub fn with_auth_runtime<R>(f: impl FnOnce(&AuthRuntimeState) -> R) -> R {
    let guard = auth_runtime().read().expect(
        "git auth runtime RwLock poisoned - a previous thread panicked while holding the lock",
    );
    f(&guard)
}

pub fn current_auth_runtime() -> AuthRuntimeState {
    with_auth_runtime(|runtime| runtime.clone())
}

pub fn current_git_auth_runtime() -> GitAuthRuntime {
    current_auth_runtime().git
}

fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for path in paths {
        if seen.insert(path.clone()) {
            deduped.push(path);
        }
    }
    deduped
}

fn workspace_name_from_repos(repos: &[PathBuf]) -> String {
    match repos {
        [] => "Workspace".to_string(),
        [repo] => repo
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| repo.display().to_string()),
        _ => {
            let names = repos
                .iter()
                .take(2)
                .filter_map(|repo| repo.file_name())
                .map(|name| name.to_string_lossy().to_string())
                .collect::<Vec<_>>();
            if names.is_empty() {
                format!("Workspace ({})", repos.len())
            } else if repos.len() == 2 {
                names.join(" + ")
            } else {
                format!("{} +{}", names.join(", "), repos.len() - names.len())
            }
        }
    }
}

fn default_git_provider_kind() -> String {
    "generic".to_string()
}

fn default_git_providers() -> Vec<GitProviderSettings> {
    vec![]
}

/// The pre-v3 single AI key slot. Retained so the v2 -> v3 migration can read
/// it and so a downgrade still finds a key; new writes never target it.
const AI_SECRET_ACCOUNT: &str = "ai/default";
const GIT_DEFAULT_HTTPS_ACCOUNT: &str = "git/default-https";

fn git_provider_account(provider_id: &str) -> String {
    format!("git/provider/{}", provider_id)
}

fn ai_provider_account(provider_id: &str) -> String {
    format!("ai/provider/{}", provider_id)
}

/// Model ids that are retired or fabricated, mapped to the successor a user
/// pinned to them should land on. Applied once, by the v2 -> v3 migration.
fn retired_model_successor(model: &str) -> Option<&'static str> {
    match model.trim() {
        // Retired 2026-06-01, and the shipped default that appeared in no
        // picker, so a fresh install rendered the Model row with nothing
        // selected.
        "gemini-2.0-flash" | "gemini-1.5-flash" | "gemini-1.5-pro" => Some("gemini-3.1-flash-lite"),
        // `20241022` is the Claude 3.5 snapshot date on a 4.5 name: a
        // guaranteed 404 that was offered in the picker.
        "claude-sonnet-4-5-20241022" => Some("claude-haiku-4-5"),
        // o-series rejects `max_tokens` and a non-default `temperature`, and
        // both are being retired.
        "o3" | "o4-mini" | "o1" | "o1-mini" => Some("gpt-5.6-luna"),
        _ => None,
    }
}

/// Mirror of [`AppSettings::show_change_line_stats`] for background threads,
/// which gather working-tree status without access to the `SettingsState`
/// global.
static CHANGE_LINE_STATS: AtomicBool = AtomicBool::new(false);

/// Whether working-tree refreshes should count added and removed lines per
/// file. Updated whenever settings are loaded or saved.
pub fn change_line_stats_enabled() -> bool {
    CHANGE_LINE_STATS.load(Ordering::Relaxed)
}

fn sync_change_line_stats(settings: &AppSettings) {
    CHANGE_LINE_STATS.store(settings.show_change_line_stats, Ordering::Relaxed);
}

fn auth_runtime() -> &'static RwLock<AuthRuntimeState> {
    static AUTH_RUNTIME: OnceLock<RwLock<AuthRuntimeState>> = OnceLock::new();
    AUTH_RUNTIME.get_or_init(|| RwLock::new(AuthRuntimeState::default()))
}

/// Keychain credentials held in memory, by keychain account.
///
/// Reading the keychain is slow and can prompt the user, so it is read once at
/// startup and kept here; the setters that write a credential update it, and
/// everything else resolves credentials from it.
#[derive(Debug, Clone, Default)]
struct SecretCache {
    secrets: BTreeMap<String, String>,
}

impl SecretCache {
    fn get(&self, account: &str) -> Option<&str> {
        self.secrets.get(account).map(String::as_str)
    }

    /// Records what the keychain holds for `account`; `None` means nothing.
    fn record(&mut self, account: &str, secret: Option<String>) {
        match secret {
            Some(secret) => {
                self.secrets.insert(account.to_string(), secret);
            }
            None => {
                self.secrets.remove(account);
            }
        }
    }
}

/// The keychain accounts [`build_auth_runtime`] can resolve for `settings`:
/// one per credential the settings say is stored, and none for the rest.
fn secret_accounts(settings: &AppSettings) -> Vec<String> {
    let mut accounts: Vec<String> = AiProvider::ALL
        .iter()
        .filter(|provider| settings.ai.has_key_for(**provider))
        .map(|provider| ai_provider_account(provider.id()))
        .collect();
    if settings.ai.has_api_key {
        accounts.push(AI_SECRET_ACCOUNT.to_string());
    }
    if settings.git.has_https_token {
        accounts.push(GIT_DEFAULT_HTTPS_ACCOUNT.to_string());
    }
    accounts.extend(
        settings
            .git
            .providers
            .iter()
            .filter(|provider| provider.has_token)
            .map(|provider| git_provider_account(&provider.id)),
    );
    accounts
}

/// The credentials and auth settings git and AI requests run with, from the
/// settings and the credentials held in memory.
fn build_auth_runtime(settings: &AppSettings, secrets: &SecretCache) -> AuthRuntimeState {
    AuthRuntimeState {
        ai_api_keys: resolve_ai_api_keys(&settings.ai, secrets),
        git: GitAuthRuntime {
            ssh_key_path: settings.git.ssh_key_path.as_ref().map(PathBuf::from),
            signing_mode: settings.git.signing_mode(),
            signing_key: settings
                .git
                .signing_key
                .clone()
                .filter(|key| !key.trim().is_empty()),
            skip_commit_hooks: settings.git.skip_commit_hooks,
            providers: settings
                .git
                .providers
                .iter()
                .map(|provider| GitProviderRuntime {
                    id: provider.id.clone(),
                    kind: provider.kind.clone(),
                    display_name: provider.display_name.clone(),
                    host: provider.host.clone(),
                    username: provider.username.clone(),
                    login: provider
                        .verified
                        .as_ref()
                        .map(|account| account.login.clone()),
                    token: resolve_provider_token(provider, secrets),
                    use_for_https: provider.use_for_https,
                })
                .collect(),
        },
    }
}

/// Every provider's key, for the providers that claim one.
fn resolve_ai_api_keys(settings: &AiSettings, secrets: &SecretCache) -> BTreeMap<String, String> {
    let mut keys = BTreeMap::new();
    for provider in AiProvider::ALL {
        if !settings.has_key_for(*provider) {
            continue;
        }
        if let Some(secret) = secrets.get(&ai_provider_account(provider.id())) {
            keys.insert(provider.id().to_string(), secret.to_string());
        }
    }

    // Pre-v3 files still resolve through the shared slot for the active
    // provider, and a key that could not be moved to the keychain through the
    // settings file.
    let active = settings.provider.id();
    if settings.has_api_key && !keys.contains_key(active) {
        if let Some(secret) = secrets.get(AI_SECRET_ACCOUNT) {
            keys.insert(active.to_string(), secret.to_string());
        }
    }
    for provider in AiProvider::ALL {
        if let Some(secret) = settings.legacy_key_for(*provider) {
            keys.entry(provider.id().to_string())
                .or_insert_with(|| secret.to_string());
        }
    }

    keys
}

fn resolve_git_https_token(settings: &GitSettings, secrets: &SecretCache) -> Option<String> {
    if settings.has_https_token {
        secrets
            .get(GIT_DEFAULT_HTTPS_ACCOUNT)
            .map(str::to_string)
            .or_else(|| settings.legacy_https_token.clone())
    } else {
        settings.legacy_https_token.clone()
    }
}

fn resolve_provider_token(provider: &GitProviderSettings, secrets: &SecretCache) -> Option<String> {
    if provider.has_token {
        secrets
            .get(&git_provider_account(&provider.id))
            .map(str::to_string)
            .or_else(|| provider.legacy_token.clone())
    } else {
        provider.legacy_token.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_settings_state() -> SettingsState {
        SettingsState::for_tests(MemoryStore::default())
    }

    // ── Credentials ───────────────────────────────────────────────

    fn cache_with(entries: &[(&str, &str)]) -> SecretCache {
        let mut cache = SecretCache::default();
        for (account, secret) in entries {
            cache.record(account, Some(secret.to_string()));
        }
        cache
    }

    fn provider(id: &str, has_token: bool) -> GitProviderSettings {
        GitProviderSettings {
            id: id.to_string(),
            kind: "github".to_string(),
            display_name: id.to_string(),
            host: format!("{id}.example"),
            username: "user".to_string(),
            legacy_token: None,
            has_token,
            use_for_https: true,
            verified: None,
        }
    }

    fn legacy_secrets_file(dir: &Path) -> PathBuf {
        let path = dir.join("settings.json");
        let json = r#"{
            "theme": "Nord",
            "ai": {"provider": "openai", "api_key": "ai-secret"},
            "git": {
                "https_token": "git-secret",
                "providers": [
                    {"id": "p", "display_name": "GitHub", "host": "github.com", "token": "p-secret"}
                ]
            }
        }"#;
        std::fs::write(&path, json).unwrap();
        path
    }

    #[test]
    fn plaintext_secrets_move_to_the_keychain_and_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = legacy_secrets_file(dir.path());
        let mut state = SettingsState::load(path.clone(), Arc::new(MemoryStore::default()));
        assert!(state.take_warnings().is_empty());
        state.load_secrets();
        let runtime = build_auth_runtime(&state.settings, &state.secrets);
        assert_eq!(runtime.ai_api_keys["openai"], "ai-secret");
        assert_eq!(runtime.git.providers[0].token.as_deref(), Some("p-secret"));
        assert_eq!(state.unscoped_https_token().as_deref(), Some("git-secret"));

        state.save_blocking().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("secret\""), "{written}");
        assert!(written.contains("Nord"));
    }

    #[test]
    fn plaintext_secrets_stay_in_the_file_while_there_is_no_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let path = legacy_secrets_file(dir.path());
        let mut state = SettingsState::load(path.clone(), Arc::new(MemoryStore::failing()));
        assert_eq!(
            state.take_warnings(),
            [LoadWarning::SecretsLeftInFile(SecretError::NoStore)]
        );
        state.load_secrets();
        assert!(state.has_ai_api_key_for(AiProvider::OpenAi));

        // The key belongs to the provider it was saved for, whichever is
        // active by the time it is used or moved.
        state.settings.ai.set_active_provider(AiProvider::Anthropic);
        let runtime = build_auth_runtime(&state.settings, &state.secrets);
        assert_eq!(runtime.ai_api_keys.len(), 1);
        assert_eq!(runtime.ai_api_keys["openai"], "ai-secret");
        state.save_blocking().unwrap();
        drop(state);

        let mut state = SettingsState::load(path.clone(), Arc::new(MemoryStore::default()));
        assert!(state.take_warnings().is_empty());
        state.load_secrets();
        let runtime = build_auth_runtime(&state.settings, &state.secrets);
        assert_eq!(runtime.ai_api_keys["openai"], "ai-secret");
        assert_eq!(runtime.ai_api_keys.len(), 1);
        assert_eq!(runtime.git.providers[0].token.as_deref(), Some("p-secret"));
        state.save_blocking().unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("secret\""), "{written}");
    }

    #[test]
    fn a_refused_credential_changes_nothing() {
        let mut state = SettingsState::for_tests(MemoryStore::failing());
        state.settings.git.providers = vec![provider("p", true)];
        state
            .secrets
            .record(&git_provider_account("p"), Some("token".into()));

        assert_eq!(
            state.set_git_provider_token("p", None),
            Err(SecretError::NoStore)
        );
        assert!(state.settings.git.providers[0].has_token);
        assert_eq!(
            state.set_ai_api_key_for(AiProvider::OpenAi, Some("key")),
            Err(SecretError::NoStore)
        );
        assert!(!state.has_ai_api_key_for(AiProvider::OpenAi));
        assert_eq!(
            state.replace_git_providers(Vec::new()),
            Err(SecretError::NoStore)
        );
        assert!(state.settings.git.providers.is_empty());
    }

    // ── Loading and running more than once ────────────────────────

    #[test]
    fn a_corrupt_file_is_set_aside_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ \"theme\": \"Nord\"").unwrap();
        let mut state = SettingsState::load(path.clone(), Arc::new(MemoryStore::default()));
        let warnings = state.take_warnings();
        let [LoadWarning::Corrupt {
            backup: Some(backup),
        }] = warnings.as_slice()
        else {
            panic!("unexpected {warnings:?}");
        };
        assert!(backup.exists());
        state.save_blocking().unwrap();
        assert!(path.exists());
    }

    /// Two instances open at once: neither undoes the other's changes, and
    /// the second does not take the first for a crash.
    #[test]
    fn two_instances_keep_each_others_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let open = || SettingsState::load(path.clone(), Arc::new(MemoryStore::default()));

        let mut first = open();
        assert!(first.mark_startup());
        first.save_blocking().unwrap();
        let mut second = open();
        assert!(second.mark_startup(), "the first is running, not crashed");
        second.add_recent_repo("/second".into());
        second.save_blocking().unwrap();

        first.settings.confirm_destructive_operations = false;
        first.add_recent_repo("/first".into());
        first.save_blocking().unwrap();
        second.mark_clean_exit();

        drop(second);
        drop(first);
        let mut third = open();
        assert!(!third.settings.confirm_destructive_operations);
        assert_eq!(
            third.settings.recent_repos,
            [PathBuf::from("/first"), PathBuf::from("/second")]
        );
        assert!(!third.mark_startup(), "the first never exited cleanly");
    }

    #[test]
    fn secret_cache_forgets_a_removed_secret() {
        let mut cache = cache_with(&[("git/default-https", "token")]);
        assert_eq!(cache.get("git/default-https"), Some("token"));
        cache.record("git/default-https", None);
        assert_eq!(cache.get("git/default-https"), None);
    }

    #[test]
    fn secret_accounts_lists_only_stored_credentials() {
        let mut settings = AppSettings::default();
        assert!(secret_accounts(&settings).is_empty());

        settings.git.has_https_token = true;
        settings.git.providers = vec![provider("with", true), provider("without", false)];
        settings.ai.set_has_key_for(AiProvider::ALL[0], true);

        let accounts = secret_accounts(&settings);
        assert!(accounts.contains(&ai_provider_account(AiProvider::ALL[0].id())));
        assert!(accounts.contains(&GIT_DEFAULT_HTTPS_ACCOUNT.to_string()));
        assert!(accounts.contains(&git_provider_account("with")));
        assert!(!accounts.contains(&git_provider_account("without")));
    }

    #[test]
    fn auth_runtime_resolves_credentials_from_memory() {
        let mut settings = AppSettings::default();
        settings.git.has_https_token = true;
        settings.git.ssh_key_path = Some("/keys/id".to_string());
        settings.git.providers = vec![provider("forge", true), provider("other", false)];
        let ai_provider = AiProvider::ALL[0];
        settings.ai.set_has_key_for(ai_provider, true);

        let cache = cache_with(&[
            (GIT_DEFAULT_HTTPS_ACCOUNT, "https-token"),
            (&git_provider_account("forge"), "forge-token"),
            (&git_provider_account("other"), "ignored"),
            (&ai_provider_account(ai_provider.id()), "ai-key"),
        ]);
        let runtime = build_auth_runtime(&settings, &cache);

        assert_eq!(
            resolve_git_https_token(&settings.git, &cache).as_deref(),
            Some("https-token")
        );
        assert_eq!(runtime.git.ssh_key_path, Some(PathBuf::from("/keys/id")));
        assert_eq!(
            runtime.git.providers[0].token.as_deref(),
            Some("forge-token")
        );
        // A provider whose settings say it has no token gets none, whatever
        // memory holds under its account.
        assert_eq!(runtime.git.providers[1].token, None);
        assert_eq!(
            runtime
                .ai_api_keys
                .get(ai_provider.id())
                .map(String::as_str),
            Some("ai-key")
        );
    }

    #[test]
    fn the_unscoped_token_falls_back_to_the_legacy_value() {
        let mut settings = AppSettings::default();
        settings.git.has_https_token = true;
        settings.git.legacy_https_token = Some("legacy".to_string());
        assert_eq!(
            resolve_git_https_token(&settings.git, &SecretCache::default()).as_deref(),
            Some("legacy")
        );
    }

    #[test]
    fn a_settings_file_from_before_the_signing_mode_keeps_its_choice() {
        let signing = |json: &str| {
            serde_json::from_str::<GitSettings>(json)
                .unwrap()
                .signing_mode()
        };
        assert_eq!(
            signing(r#"{"sign_commits": true, "gpg_key_id": "ABCD"}"#),
            SigningMode::Gpg
        );
        assert_eq!(
            signing(r#"{"sign_commits": false}"#),
            SigningMode::FollowGitConfig
        );
        assert_eq!(
            signing(r#"{"sign_commits": true, "signing_mode": "off"}"#),
            SigningMode::Off
        );

        let old: GitSettings = serde_json::from_str(r#"{"gpg_key_id": "ABCD"}"#).unwrap();
        assert_eq!(old.signing_key.as_deref(), Some("ABCD"));
        let saved = serde_json::to_value(&old).unwrap();
        assert_eq!(saved["signing_key"], "ABCD");
        assert!(saved.get("sign_commits").is_none());
    }

    /// The old switch is not written back, so the mode it stood for has to be:
    /// a file that signed its commits must still sign them after it has been
    /// loaded, saved and loaded again, which is what two launches do.
    #[test]
    fn the_old_signing_switch_survives_being_saved_and_read_again() {
        let relaunched = |json: &str| {
            let mut state = test_settings_state();
            state.settings = serde_json::from_str(json).expect("old settings parse");
            state.migrate_settings();
            let saved = serde_json::to_string(&state.settings).expect("serialize");
            assert!(!saved.contains("sign_commits"), "the old key is dropped");
            let mut state = test_settings_state();
            state.settings = serde_json::from_str(&saved).expect("saved settings parse");
            state.migrate_settings();
            state.settings.git
        };

        let signed = relaunched(r#"{"git": {"sign_commits": true, "gpg_key_id": "ABCD"}}"#);
        assert_eq!(signed.signing_mode(), SigningMode::Gpg);
        assert_eq!(signed.stored_signing_mode, Some(SigningMode::Gpg));
        assert_eq!(signed.signing_key.as_deref(), Some("ABCD"));

        // A mode chosen since outranks the old switch, and stays chosen.
        let chosen = relaunched(r#"{"git": {"sign_commits": true, "signing_mode": "ssh"}}"#);
        assert_eq!(chosen.signing_mode(), SigningMode::Ssh);

        // A file that never signed has nothing to carry over: it follows
        // git's config, as a new installation does.
        let unsigned = relaunched(r#"{"git": {"sign_commits": false}}"#);
        assert_eq!(unsigned.signing_mode(), SigningMode::FollowGitConfig);
        assert_eq!(unsigned.stored_signing_mode, None);
    }

    #[test]
    fn the_runtime_carries_the_signing_choice_and_verified_login() {
        let mut settings = AppSettings::default();
        settings.git.stored_signing_mode = Some(SigningMode::Ssh);
        settings.git.signing_key = Some("  ".to_string());
        settings.git.skip_commit_hooks = true;
        let mut account = provider("forge", true);
        account.verified = Some(VerifiedAccount {
            login: "octocat".to_string(),
            user_id: Some(583231),
            name: None,
            avatar_url: None,
            token_kind: TokenKind::OAuth,
            scopes: Some(vec!["repo".to_string()]),
            expires_at: None,
            verified_at: Utc::now(),
        });
        settings.git.providers = vec![account];

        let runtime = build_auth_runtime(&settings, &SecretCache::default()).git;
        assert_eq!(runtime.signing_mode, SigningMode::Ssh);
        assert_eq!(runtime.signing_key, None, "a blank key means git's own");
        assert!(runtime.skip_commit_hooks);
        assert_eq!(runtime.providers[0].login.as_deref(), Some("octocat"));
    }

    #[test]
    fn auth_runtime_resolves_the_shared_ai_slot_for_the_active_provider() {
        let mut settings = AppSettings::default();
        settings.ai.has_api_key = true;
        let cache = cache_with(&[(AI_SECRET_ACCOUNT, "shared-key")]);
        let runtime = build_auth_runtime(&settings, &cache);
        assert_eq!(
            runtime
                .ai_api_keys
                .get(settings.ai.provider.id())
                .map(String::as_str),
            Some("shared-key")
        );
    }

    // ── Settings writer ───────────────────────────────────────────

    #[test]
    fn only_a_write_followed_by_one_to_the_same_file_is_superseded() {
        let a = Path::new("a.json");
        let b = Path::new("b.json");
        assert_eq!(superseded_writes(&[]), Vec::<bool>::new());
        assert_eq!(superseded_writes(&[a]), vec![false]);
        assert_eq!(superseded_writes(&[a, a, a]), vec![true, true, false]);
        assert_eq!(superseded_writes(&[a, b, a]), vec![false, false, false]);
    }

    #[test]
    fn every_ack_fires_once_the_covering_write_is_done() {
        let dir = std::env::temp_dir().join(format!("rgitui-settings-writer-{}", Uuid::new_v4()));
        let path = dir.join("settings.json");
        let mut receivers = Vec::new();
        let batch = (0..3)
            .map(|index| {
                let (ack, received) = sync_channel(1);
                receivers.push(received);
                WriteRequest {
                    config_path: path.clone(),
                    settings: Box::new(AppSettings {
                        max_recent_repos: index,
                        ..AppSettings::default()
                    }),
                    saved: Arc::default(),
                    ack: Some(ack),
                }
            })
            .collect();

        perform_writes(batch);

        for received in receivers {
            assert!(received.try_recv().is_ok());
        }
        let written: AppSettings =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written.max_recent_repos, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Layout ────────────────────────────────────────────────────

    /// A layout saved before the graph could be hidden must keep showing it.
    #[test]
    fn layout_without_graph_hidden_shows_the_graph() {
        let layout: LayoutSettings = serde_json::from_str(
            r#"{"sidebar_width":300.0,"detail_panel_width":400.0,"diff_viewer_height":500.0,"commit_input_height":350.0}"#,
        )
        .expect("legacy layout parses");
        assert!(!layout.graph_hidden);
        assert_eq!(layout.diff_viewer_height, 500.0);
    }

    #[test]
    fn a_layout_without_a_dragged_details_split_loads_with_the_automatic_one() {
        let restored: LayoutSettings =
            serde_json::from_str(r#"{"sidebar_width": 300.0}"#).expect("layout parses");
        assert_eq!(restored.detail_metadata_height, None);

        let dragged = LayoutSettings {
            detail_metadata_height: Some(240.0),
            ..LayoutSettings::default()
        };
        let json = serde_json::to_string(&dragged).expect("layout serializes");
        let restored: LayoutSettings = serde_json::from_str(&json).expect("layout parses");
        assert_eq!(restored, dragged);
    }

    #[test]
    fn graph_hidden_round_trips() {
        let layout = LayoutSettings {
            graph_hidden: true,
            ..LayoutSettings::default()
        };
        let json = serde_json::to_string(&layout).expect("layout serializes");
        let restored: LayoutSettings = serde_json::from_str(&json).expect("layout parses");
        assert_eq!(restored, layout);
    }

    #[test]
    fn privacy_defaults_hold_for_settings_files_from_before_them() {
        let old: AppSettings = serde_json::from_str("{}").expect("empty settings parse");
        for settings in [AppSettings::default(), old] {
            assert!(settings.fetch_avatars);
            assert!(!settings.load_third_party_images);
        }
    }

    // ── Pull with uncommitted changes ─────────────────────────────

    /// A settings file written before the choice existed has to load, and to
    /// the default that leaves the decision with git.
    #[test]
    fn settings_without_a_pull_policy_let_git_decide() {
        let settings: AppSettings = serde_json::from_str("{}").expect("empty settings parse");
        assert_eq!(settings.pull_local_changes, PullLocalChanges::GitDecides);
        assert_eq!(settings.pull_diverged, PullDiverged::GitConfig);
    }

    #[test]
    fn the_diverged_pull_choice_round_trips_by_its_snake_case_name() {
        for (choice, name) in [
            (PullDiverged::GitConfig, "\"git_config\""),
            (PullDiverged::Merge, "\"merge\""),
            (PullDiverged::Rebase, "\"rebase\""),
        ] {
            assert_eq!(serde_json::to_string(&choice).unwrap(), name);
            assert_eq!(serde_json::from_str::<PullDiverged>(name).unwrap(), choice);
        }
    }

    #[test]
    fn pull_policy_round_trips_by_its_snake_case_name() {
        for (policy, name) in [
            (PullLocalChanges::GitDecides, "\"git_decides\""),
            (PullLocalChanges::Autostash, "\"autostash\""),
            (PullLocalChanges::RequireClean, "\"require_clean\""),
        ] {
            assert_eq!(serde_json::to_string(&policy).unwrap(), name);
            assert_eq!(
                serde_json::from_str::<PullLocalChanges>(name).unwrap(),
                policy
            );
        }
    }

    // ── AI provider catalogue coherence ───────────────────────────

    /// The bug this guards is not hypothetical: the shipped default was
    /// `gemini-2.0-flash`, which appeared in no picker, so a fresh install
    /// rendered the Model row with nothing selected at all.
    #[test]
    fn default_model_is_the_default_provider_model() {
        assert_eq!(default_ai_model(), default_ai_provider().default_model());
    }

    #[test]
    fn every_provider_has_a_distinct_id_and_a_default_model() {
        let mut ids: Vec<&str> = AiProvider::ALL.iter().map(|p| p.id()).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "provider ids must be unique");

        for provider in AiProvider::ALL {
            assert!(!provider.default_model().is_empty());
            assert!(provider
                .key_url()
                .is_none_or(|url| url.starts_with("https://")));
            assert!(!provider.display_name().is_empty());
            assert_eq!(AiProvider::from_id(provider.id()), Some(*provider));
        }
    }

    #[test]
    fn no_default_model_is_a_retired_id() {
        for provider in AiProvider::ALL {
            assert_eq!(
                retired_model_successor(provider.default_model()),
                None,
                "{} ships a retired default",
                provider.id()
            );
        }
    }

    #[test]
    fn provider_id_parsing_is_lenient_about_case_and_whitespace() {
        assert_eq!(
            AiProvider::from_id("Anthropic"),
            Some(AiProvider::Anthropic)
        );
        assert_eq!(AiProvider::from_id("  OpenAI "), Some(AiProvider::OpenAi));
        assert_eq!(
            AiProvider::from_id("openrouter"),
            Some(AiProvider::OpenRouter)
        );
        assert_eq!(
            AiProvider::from_id("aiapi-network"),
            Some(AiProvider::AiApiNetwork)
        );
        assert_eq!(AiProvider::from_id("bard"), None);
    }

    #[test]
    fn only_openai_compatible_providers_accept_a_base_url_override() {
        assert!(AiProvider::OpenAi.is_openai_compatible());
        assert!(AiProvider::DeepSeek.is_openai_compatible());
        assert!(AiProvider::OpenRouter.is_openai_compatible());
        assert!(AiProvider::AiApiNetwork.is_openai_compatible());
        assert!(AiProvider::Local.is_openai_compatible());
        assert!(!AiProvider::Gemini.is_openai_compatible());
        assert!(!AiProvider::Anthropic.is_openai_compatible());
    }

    // ── per-provider endpoints ────────────────────────────────────

    /// One shared override redirected OpenAI, DeepSeek and OpenRouter at
    /// once. It belongs to the provider that was active when it was set.
    #[test]
    fn the_old_shared_base_url_moves_to_the_active_provider_only() {
        let json = r#"{ "ai": { "provider": "deepseek", "base_url_override": "http://localhost:11434/v1" } }"#;
        let mut settings: AppSettings = serde_json::from_str(json).unwrap();
        assert!(settings.ai.adopt_legacy_base_url());
        assert_eq!(
            settings.ai.endpoint_for(AiProvider::DeepSeek).base_url,
            "http://localhost:11434/v1"
        );
        assert!(settings
            .ai
            .endpoint_for(AiProvider::OpenAi)
            .base_url
            .is_empty());
        assert!(settings
            .ai
            .endpoint_for(AiProvider::OpenRouter)
            .base_url
            .is_empty());
        assert!(!settings.ai.adopt_legacy_base_url(), "runs once");

        let written = serde_json::to_string(&settings).unwrap();
        assert!(!written.contains("base_url_override"));
    }

    #[test]
    fn an_endpoint_set_on_a_provider_that_cannot_honour_it_is_ignored() {
        let mut ai = AiSettings::default();
        ai.endpoints.insert(
            AiProvider::Gemini.id().into(),
            AiEndpoint {
                base_url: "https://gw.example.com/v1".into(),
                allow_insecure_http: false,
            },
        );
        assert_eq!(ai.endpoint_for(AiProvider::Gemini), AiEndpoint::default());
    }

    #[test]
    fn a_verification_vouches_only_for_the_endpoint_it_was_made_against() {
        let mut ai = AiSettings::default();
        ai.mark_verified(AiProvider::OpenAi, 100);
        assert_eq!(ai.verified_at_for(AiProvider::OpenAi), Some(100));
        ai.set_endpoint_for(
            AiProvider::OpenAi,
            AiEndpoint {
                base_url: "https://gw.example.com/v1".into(),
                allow_insecure_http: false,
            },
        );
        assert_eq!(ai.verified_at_for(AiProvider::OpenAi), None);
        ai.clear_verified(AiProvider::OpenAi);
        assert!(ai.verified_at.is_empty());
    }

    #[test]
    fn message_options_out_of_range_are_brought_back_inside_it() {
        let options = AiMessageOptions {
            subject_limit: 64,
            style_examples: 99,
            temperature: f32::NAN,
            max_output_tokens: 1,
            language: "  German ".into(),
            ..AiMessageOptions::default()
        }
        .sanitized();
        assert_eq!(options.subject_limit, 72);
        assert_eq!(options.style_examples, AiMessageOptions::MAX_STYLE_EXAMPLES);
        assert_eq!(options.temperature, 0.3);
        assert_eq!(
            options.max_output_tokens,
            AiMessageOptions::MIN_OUTPUT_TOKENS
        );
        assert_eq!(options.language, "German");
    }

    // ── AiSettings model memory ───────────────────────────────────

    #[test]
    fn switching_provider_preserves_each_providers_model_choice() {
        let mut ai = AiSettings::default();
        ai.set_active_model("gemini-3.1-pro-preview");

        ai.set_active_provider(AiProvider::OpenAi);
        assert_eq!(ai.model, AiProvider::OpenAi.default_model());
        ai.set_active_model("gpt-5.4");

        ai.set_active_provider(AiProvider::Gemini);
        assert_eq!(ai.model, "gemini-3.1-pro-preview");

        ai.set_active_provider(AiProvider::OpenAi);
        assert_eq!(ai.model, "gpt-5.4");
    }

    #[test]
    fn model_for_never_returns_another_providers_model() {
        let mut ai = AiSettings::default();
        ai.set_active_model("gemini-3.1-pro-preview");
        assert_eq!(
            ai.model_for(AiProvider::Anthropic),
            AiProvider::Anthropic.default_model()
        );
    }

    #[test]
    fn key_flags_are_tracked_per_provider() {
        let mut ai = AiSettings::default();
        ai.set_has_key_for(AiProvider::Gemini, true);
        assert!(ai.has_key_for(AiProvider::Gemini));
        assert!(ai.has_api_key, "the active provider mirror must follow");
        assert!(!ai.has_key_for(AiProvider::Anthropic));

        // Switching to a provider with no key must not keep asserting
        // "connected" — that false state is what enabled the AI button for a
        // provider the app had no credential for.
        ai.set_active_provider(AiProvider::Anthropic);
        assert!(!ai.has_api_key);
    }

    // ── settings file compatibility ───────────────────────────────

    #[test]
    fn v2_settings_load_with_every_new_field_defaulted() {
        let json = r#"{
            "version": 2,
            "ai": { "provider": "openai", "model": "gpt-5.4", "has_api_key": true }
        }"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.ai.provider, AiProvider::OpenAi);
        assert_eq!(settings.ai.model, "gpt-5.4");
        assert!(settings.ai.has_api_key_for.is_empty());
        assert!(settings.ai.models_by_provider.is_empty());
        assert!(settings.ai.endpoints.is_empty());
        assert_eq!(settings.ai.message, AiMessageOptions::default());
        assert!(settings.ai.openrouter_attribution);
    }

    #[test]
    fn a_file_from_before_the_graph_node_and_motion_settings_loads_their_defaults() {
        let settings: AppSettings = serde_json::from_str(r#"{ "version": 3 }"#).unwrap();
        assert_eq!(settings.graph_node_style, GraphNodeStyle::Avatars);
        assert!(!settings.reduce_motion);
    }

    /// A file from before these were saved, or one naming only some of them,
    /// keeps the defaults for the rest.
    #[test]
    fn the_graph_display_settings_are_saved_and_default_one_by_one() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.graph_display, GraphDisplaySettings::default());

        let settings: AppSettings = serde_json::from_str(
            r#"{ "graph_display": { "author_column": false, "absolute_dates": true } }"#,
        )
        .unwrap();
        let expected = GraphDisplaySettings {
            author_column: false,
            absolute_dates: true,
            ..Default::default()
        };
        assert_eq!(settings.graph_display, expected);

        let json = serde_json::to_string(&settings).unwrap();
        let again: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(again.graph_display, expected);
    }

    #[test]
    fn graph_node_style_and_reduce_motion_round_trip() {
        let settings: AppSettings =
            serde_json::from_str(r#"{ "graph_node_style": "dots", "reduce_motion": true }"#)
                .unwrap();
        assert_eq!(settings.graph_node_style, GraphNodeStyle::Dots);
        assert!(settings.reduce_motion);
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains(r#""graph_node_style":"dots""#), "{json}");
    }

    #[test]
    fn an_unknown_provider_falls_back_instead_of_failing_the_file() {
        let json = r#"{ "version": 3, "ai": { "provider": "bard" } }"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.ai.provider, AiProvider::default());
        // And the raw value is still recoverable, which is what lets `init`
        // tell the user which id it did not understand.
        let stored = serde_json::from_str(json).unwrap();
        assert_eq!(raw_ai_provider(&stored), Some("bard"));
    }

    #[test]
    fn a_miscased_provider_resolves_rather_than_falling_back() {
        let json = r#"{ "ai": { "provider": "Anthropic" } }"#;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.ai.provider, AiProvider::Anthropic);
    }

    #[test]
    fn the_api_key_never_reaches_the_settings_file() {
        let mut settings = AppSettings::default();
        settings.ai.legacy_api_key = Some("sk-should-never-be-written".into());
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains("sk-should-never-be-written"));
    }

    #[test]
    fn v2_to_v3_remaps_retired_model_ids() {
        let mut state = test_settings_state();
        state.settings.version = 2;
        state.settings.ai.model = "gemini-2.0-flash".into();

        assert!(state.migrate_settings());

        assert_eq!(state.settings.version, CURRENT_SETTINGS_VERSION);
        assert_eq!(state.settings.ai.model, "gemini-3.1-flash-lite");
    }

    #[test]
    fn v2_to_v3_leaves_a_live_model_alone() {
        let mut state = test_settings_state();
        state.settings.version = 2;
        state.settings.ai.model = "gemini-2.5-pro".into();

        state.migrate_settings();

        assert_eq!(state.settings.ai.model, "gemini-2.5-pro");
    }

    #[test]
    fn retired_ids_map_to_a_successor_of_the_same_provider_family() {
        assert_eq!(
            retired_model_successor("claude-sonnet-4-5-20241022"),
            Some("claude-haiku-4-5")
        );
        assert_eq!(retired_model_successor("o4-mini"), Some("gpt-5.6-luna"));
        assert_eq!(retired_model_successor("deepseek-v4-flash"), None);
    }

    #[test]
    fn ai_provider_accounts_are_distinct_and_namespaced() {
        let accounts: Vec<String> = AiProvider::ALL
            .iter()
            .map(|p| ai_provider_account(p.id()))
            .collect();
        assert_eq!(accounts[0], "ai/provider/gemini");
        for account in &accounts {
            assert!(account.starts_with("ai/provider/"));
            assert_ne!(account, AI_SECRET_ACCOUNT);
            assert!(!account.starts_with("git/"));
        }
    }

    #[test]
    fn migrates_legacy_last_workspace_into_workspace_snapshot() {
        let mut state = test_settings_state();
        state.settings.last_workspace =
            vec![PathBuf::from("/tmp/repo-a"), PathBuf::from("/tmp/repo-b")];

        state.migrate_legacy_workspace_data();

        assert_eq!(state.settings.workspaces.len(), 1);
        assert_eq!(state.settings.workspaces[0].repos.len(), 2);
        assert_eq!(
            state.settings.active_workspace_id,
            Some(state.settings.workspaces[0].id.clone())
        );
    }

    #[test]
    fn save_workspace_snapshot_updates_existing_workspace() {
        let mut state = test_settings_state();
        let first_id = state
            .save_workspace_snapshot(
                None,
                vec![PathBuf::from("/tmp/repo-a")],
                0,
                LayoutSettings::default(),
            )
            .expect("save_workspace_snapshot should return an id for non-empty repo lists");

        let second_id = state
            .save_workspace_snapshot(
                Some(&first_id),
                vec![PathBuf::from("/tmp/repo-a"), PathBuf::from("/tmp/repo-b")],
                1,
                LayoutSettings::default(),
            )
            .expect("save_workspace_snapshot should return an id for non-empty repo lists");

        assert_eq!(first_id, second_id);
        assert_eq!(state.settings.workspaces.len(), 1);
        assert_eq!(state.settings.workspaces[0].repos.len(), 2);
        assert_eq!(state.settings.workspaces[0].active_repo_index, 1);
    }

    #[test]
    fn the_repository_in_front_is_recorded_by_path() {
        let mut state = test_settings_state();
        let repos = vec![PathBuf::from("/tmp/repo-a"), PathBuf::from("/tmp/repo-b")];
        let id = state
            .save_workspace_snapshot(None, repos, 0, LayoutSettings::default())
            .expect("save_workspace_snapshot should return an id for non-empty repo lists");
        state.set_active_repo(&id, Path::new("/tmp/repo-b"));
        assert_eq!(state.settings.workspaces[0].active_repo_index, 1);
        state.set_active_repo(&id, Path::new("/tmp/elsewhere"));
        assert_eq!(state.settings.workspaces[0].active_repo_index, 1);
    }

    #[test]
    fn set_layout_updates_the_default_and_the_saved_workspace() {
        let mut state = test_settings_state();
        let id = state
            .save_workspace_snapshot(
                None,
                vec![PathBuf::from("/tmp/repo-a")],
                0,
                LayoutSettings::default(),
            )
            .expect("save_workspace_snapshot should return an id for non-empty repo lists");
        let resized = LayoutSettings {
            detail_panel_width: 412.0,
            graph_hidden: true,
            ..LayoutSettings::default()
        };

        state.set_layout(Some(&id), resized);

        assert_eq!(state.settings.layout.detail_panel_width, 412.0);
        assert!(state.settings.layout.graph_hidden);
        assert_eq!(
            state.settings.workspaces[0].layout.detail_panel_width,
            412.0
        );
        assert!(state.settings.workspaces[0].layout.graph_hidden);
    }

    #[test]
    fn set_layout_without_a_workspace_updates_only_the_default() {
        let mut state = test_settings_state();
        state.settings.workspaces = vec![stored_workspace("other", "/tmp/other", Utc::now())];
        let resized = LayoutSettings {
            sidebar_width: 300.0,
            ..LayoutSettings::default()
        };

        state.set_layout(None, resized);

        assert_eq!(state.settings.layout.sidebar_width, 300.0);
        assert_eq!(
            state.settings.workspaces[0].layout.sidebar_width,
            LayoutSettings::default().sidebar_width
        );
    }

    #[test]
    fn recent_workspaces_are_sorted_newest_first() {
        let mut state = test_settings_state();
        let now = Utc::now();
        state.settings.workspaces = vec![
            stored_workspace("older", "/tmp/older", now),
            stored_workspace("newer", "/tmp/newer", now + chrono::TimeDelta::seconds(10)),
        ];

        let recent = state.recent_workspaces(10);

        assert_eq!(recent[0].id, "newer");
        assert_eq!(recent[1].id, "older");
    }

    /// A workspace with one repository, named after it, opened at `opened`.
    fn stored_workspace(id: &str, repo: &str, opened: DateTime<Utc>) -> StoredWorkspace {
        let repos = vec![PathBuf::from(repo)];
        StoredWorkspace {
            id: id.into(),
            name: workspace_name_from_repos(&repos),
            repos,
            active_repo_index: 0,
            layout: LayoutSettings::default(),
            created_at: opened,
            last_opened_at: opened,
            pinned: false,
            named_by_user: false,
        }
    }

    fn workspace_ids(state: &SettingsState) -> Vec<String> {
        state
            .listed_workspaces()
            .into_iter()
            .map(|workspace| workspace.id)
            .collect()
    }

    /// Every route to the home screen used to clear the active workspace, so
    /// "Restore Last" found nothing to restore.
    #[test]
    fn restore_last_falls_back_to_the_most_recently_opened_workspace() {
        let mut state = test_settings_state();
        let now = Utc::now();
        state.settings.workspaces = vec![
            stored_workspace("old", "/tmp/old", now),
            stored_workspace("new", "/tmp/new", now + chrono::TimeDelta::seconds(5)),
        ];
        state.clear_active_workspace();
        assert_eq!(
            state.most_recent_workspace().map(|w| w.id.as_str()),
            Some("new")
        );

        state.settings.active_workspace_id = Some("old".into());
        assert_eq!(
            state.most_recent_workspace().map(|w| w.id.as_str()),
            Some("old")
        );
    }

    #[test]
    fn an_empty_workspace_is_not_offered_for_restore() {
        let mut state = test_settings_state();
        state.create_workspace("Scratch", LayoutSettings::default());
        state.clear_active_workspace();
        assert!(state.most_recent_workspace().is_none());
    }

    #[test]
    fn a_renamed_workspace_keeps_its_name_when_its_repositories_change() {
        let mut state = test_settings_state();
        let id = state
            .save_workspace_snapshot(
                None,
                vec![PathBuf::from("/tmp/alpha")],
                0,
                LayoutSettings::default(),
            )
            .expect("a workspace with a repository is saved");
        assert!(state.rename_workspace(&id, "  Client work  "));
        state.save_workspace_snapshot(
            Some(&id),
            vec![PathBuf::from("/tmp/alpha"), PathBuf::from("/tmp/beta")],
            0,
            LayoutSettings::default(),
        );
        let workspace = state.workspace(&id).expect("still saved");
        assert_eq!(workspace.name, "Client work");
        assert!(workspace.named_by_user);
    }

    #[test]
    fn an_auto_named_workspace_follows_its_repositories() {
        let mut state = test_settings_state();
        let id = state
            .save_workspace_snapshot(
                None,
                vec![PathBuf::from("/tmp/alpha")],
                0,
                LayoutSettings::default(),
            )
            .expect("a workspace with a repository is saved");
        state.save_workspace_snapshot(
            Some(&id),
            vec![PathBuf::from("/tmp/alpha"), PathBuf::from("/tmp/beta")],
            0,
            LayoutSettings::default(),
        );
        assert_eq!(
            state.workspace(&id).map(|w| w.name.as_str()),
            Some("alpha + beta")
        );
    }

    #[test]
    fn a_blank_name_is_refused() {
        let mut state = test_settings_state();
        state.settings.workspaces = vec![stored_workspace("w", "/tmp/w", Utc::now())];
        assert!(!state.rename_workspace("w", "   "));
        assert!(!state.rename_workspace("missing", "Name"));
        assert_eq!(state.workspace("w").map(|w| w.name.as_str()), Some("w"));
    }

    #[test]
    fn deleting_the_active_workspace_leaves_none_active() {
        let mut state = test_settings_state();
        state.settings.workspaces = vec![stored_workspace("w", "/tmp/w", Utc::now())];
        state.settings.active_workspace_id = Some("w".into());
        assert!(state.delete_workspace("w"));
        assert!(state.settings.workspaces.is_empty());
        assert!(state.settings.active_workspace_id.is_none());
        assert!(!state.delete_workspace("w"));
    }

    #[test]
    fn a_duplicate_is_a_named_unpinned_copy() {
        let mut state = test_settings_state();
        let mut source = stored_workspace("w", "/tmp/w", Utc::now());
        source.pinned = true;
        source.layout.sidebar_width = 333.0;
        state.settings.workspaces = vec![source];
        let copy_id = state
            .duplicate_workspace("w", "w copy")
            .expect("the source exists");
        let copy = state.workspace(&copy_id).expect("the copy is saved");
        assert_ne!(copy_id, "w");
        assert_eq!(copy.name, "w copy");
        assert_eq!(copy.repos, vec![PathBuf::from("/tmp/w")]);
        assert_eq!(copy.layout.sidebar_width, 333.0);
        assert!(!copy.pinned);
        assert!(copy.named_by_user);
        assert!(state.duplicate_workspace("missing", "x").is_none());
    }

    #[test]
    fn pinned_workspaces_are_listed_first() {
        let mut state = test_settings_state();
        let now = Utc::now();
        state.settings.workspaces = vec![
            stored_workspace("a", "/tmp/a", now),
            stored_workspace("b", "/tmp/b", now + chrono::TimeDelta::seconds(5)),
            stored_workspace("c", "/tmp/c", now + chrono::TimeDelta::seconds(10)),
        ];
        assert_eq!(workspace_ids(&state), ["c", "b", "a"]);
        assert!(state.set_workspace_pinned("a", true));
        assert_eq!(workspace_ids(&state), ["a", "c", "b"]);
    }

    #[test]
    fn a_new_workspace_is_empty_named_and_active() {
        let mut state = test_settings_state();
        let id = state.create_workspace("Scratch", LayoutSettings::default());
        let workspace = state.workspace(&id).expect("saved");
        assert!(workspace.repos.is_empty());
        assert!(workspace.named_by_user);
        assert_eq!(
            state.settings.active_workspace_id.as_deref(),
            Some(id.as_str())
        );

        // Opening a repository fills it rather than starting another.
        let saved = state.save_workspace_snapshot(
            Some(&id),
            vec![PathBuf::from("/tmp/repo")],
            0,
            LayoutSettings::default(),
        );
        assert_eq!(saved.as_deref(), Some(id.as_str()));
        assert_eq!(
            state.workspace(&id).map(|w| w.name.as_str()),
            Some("Scratch")
        );
    }

    #[test]
    fn pruning_keeps_named_pinned_and_active_workspaces() {
        let mut state = test_settings_state();
        let now = Utc::now();
        let mut workspaces: Vec<StoredWorkspace> = (0..6)
            .map(|i| {
                stored_workspace(
                    &format!("auto{i}"),
                    &format!("/tmp/{i}"),
                    now + chrono::TimeDelta::seconds(i),
                )
            })
            .collect();
        workspaces[0].pinned = true;
        workspaces[1].named_by_user = true;
        state.settings.workspaces = workspaces;
        state.settings.active_workspace_id = Some("auto2".into());

        state.prune_workspaces(2);

        let mut kept: Vec<String> = state
            .settings
            .workspaces
            .iter()
            .map(|w| w.id.clone())
            .collect();
        kept.sort();
        // Two auto-named ones, the active one first and then the newest, plus
        // every pinned or named one.
        assert_eq!(kept, ["auto0", "auto1", "auto2", "auto5"]);
    }

    #[test]
    fn saving_many_repository_sets_stops_the_list_growing() {
        let mut state = test_settings_state();
        for i in 0..(MAX_AUTO_NAMED_WORKSPACES + 5) {
            state.clear_active_workspace();
            state.save_workspace_snapshot(
                None,
                vec![PathBuf::from(format!("/tmp/repo{i}"))],
                0,
                LayoutSettings::default(),
            );
        }
        assert_eq!(state.settings.workspaces.len(), MAX_AUTO_NAMED_WORKSPACES);
    }

    #[test]
    fn workspaces_saved_before_pinning_existed_load_unpinned_and_auto_named() {
        let json = r#"{"id":"x","name":"x","repos":["/tmp/x"]}"#;
        let workspace: StoredWorkspace = serde_json::from_str(json).expect("parses");
        assert!(!workspace.pinned);
        assert!(!workspace.named_by_user);
        assert_eq!(workspace.layout.right_panel_tab, RightPanelTab::Details);
        assert!(!workspace.layout.sidebar_hidden);
        assert!(workspace.layout.sidebar_sections.is_none());
    }

    #[test]
    fn removing_and_replacing_recent_repositories() {
        let mut state = test_settings_state();
        state.add_recent_repo(PathBuf::from("/tmp/a"));
        state.add_recent_repo(PathBuf::from("/tmp/b"));
        assert!(state.remove_recent_repo(Path::new("/tmp/a")));
        assert!(!state.remove_recent_repo(Path::new("/tmp/a")));
        state.replace_recent_repo(Path::new("/tmp/b"), PathBuf::from("/tmp/moved"));
        assert_eq!(
            state.settings.recent_repos,
            vec![PathBuf::from("/tmp/moved")]
        );
    }

    #[test]
    fn lowering_the_recent_limit_forgets_the_rest_at_once() {
        let mut state = test_settings_state();
        let repos: Vec<PathBuf> = ["/a", "/b", "/c"].map(PathBuf::from).into();
        state.add_open_repos(&repos, 1);
        let order = ["/b", "/a", "/c"].map(PathBuf::from);
        assert_eq!(state.settings.recent_repos, order);
        state.set_max_recent_repos(2);
        assert_eq!(state.settings.recent_repos, order[..2]);
    }

    #[test]
    fn migrate_settings_updates_version() {
        let mut state = test_settings_state();
        // Simulate old settings without version (defaults to 1 via serde)
        state.settings.version = 0;

        let migrated = state.migrate_settings();

        assert!(migrated);
        assert_eq!(state.settings.version, CURRENT_SETTINGS_VERSION);
    }

    #[test]
    fn diff_settings_kept_at_the_top_level_move_into_the_diff_section() {
        let json = r#"{
            "version": 3,
            "show_line_numbers_in_diff": false,
            "diff_view_mode": "side_by_side",
            "diff_wrap_lines": true
        }"#;
        let mut state = test_settings_state();
        state.settings = serde_json::from_str(json).expect("old settings parse");
        assert!(state.migrate_settings());
        let diff = &state.settings.diff;
        assert!(!diff.show_line_numbers);
        assert_eq!(diff.view_mode, DiffViewMode::SideBySide);
        assert!(diff.wrap_lines);
        // What was not in the old file takes its default.
        assert_eq!(diff.context_lines, ContextLines::Three);
        assert_eq!(diff.syntax_theme, AUTO_SYNTAX_THEME);

        // The old keys are not written back, and the new section reads back
        // as it was.
        let written = serde_json::to_value(&state.settings).expect("serialize");
        for key in [
            "show_line_numbers_in_diff",
            "diff_view_mode",
            "diff_wrap_lines",
        ] {
            assert!(written.get(key).is_none(), "{key} written back");
        }
        let reread: AppSettings = serde_json::from_value(written).expect("reparse");
        assert_eq!(&reread.diff, diff);
        assert!(
            !state.settings.clone().adopt_legacy_diff_settings(),
            "runs once"
        );
    }

    #[test]
    fn a_file_without_diff_settings_gets_the_defaults() {
        let settings: AppSettings = serde_json::from_str(r#"{"version": 3}"#).expect("parse");
        assert_eq!(settings.diff, DiffSettings::default());
        assert!(settings.diff.show_line_numbers);
        let partial: AppSettings =
            serde_json::from_str(r#"{"diff": {"tab_width": "eight"}}"#).expect("parse");
        assert_eq!(partial.diff.tab_width, TabWidth::Eight);
        assert_eq!(partial.diff.word_diff, WordDiff::Words);
    }

    #[test]
    fn only_ignoring_whitespace_leaves_changes_out() {
        let more_context = DiffSettings {
            context_lines: ContextLines::Ten,
            ..DiffSettings::default()
        };
        assert!(!more_context.content_options().ignores_whitespace());
        let ignoring = DiffSettings {
            ignore_whitespace: IgnoreWhitespace::Amount,
            ..DiffSettings::default()
        };
        assert!(ignoring.content_options().ignores_whitespace());
        // Presentation alone does not change the diff.
        let shown = DiffSettings {
            wrap_lines: true,
            tab_width: TabWidth::Two,
            ..DiffSettings::default()
        };
        assert_eq!(
            shown.content_options(),
            DiffSettings::default().content_options()
        );
    }

    #[test]
    fn migrate_settings_no_migration_needed_for_current_version() {
        let mut state = test_settings_state();
        state.settings.version = CURRENT_SETTINGS_VERSION;

        let migrated = state.migrate_settings();

        assert!(!migrated);
        assert_eq!(state.settings.version, CURRENT_SETTINGS_VERSION);
    }

    // --- dedup_paths ---

    #[test]
    fn dedup_paths_removes_duplicates() {
        let paths = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/a"),
        ];
        let result = dedup_paths(paths);
        assert_eq!(result, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn dedup_paths_preserves_order() {
        let paths = vec![
            PathBuf::from("/c"),
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/a"),
        ];
        let result = dedup_paths(paths);
        assert_eq!(
            result,
            vec![
                PathBuf::from("/c"),
                PathBuf::from("/a"),
                PathBuf::from("/b")
            ]
        );
    }

    #[test]
    fn dedup_paths_empty_input() {
        let result = dedup_paths(vec![]);
        assert!(result.is_empty());
    }

    #[test]
    fn dedup_paths_no_duplicates() {
        let paths = vec![PathBuf::from("/x"), PathBuf::from("/y")];
        let result = dedup_paths(paths.clone());
        assert_eq!(result, paths);
    }

    // --- workspace_name_from_repos ---

    #[test]
    fn workspace_name_empty_repos_is_workspace() {
        assert_eq!(workspace_name_from_repos(&[]), "Workspace");
    }

    #[test]
    fn workspace_name_single_repo_uses_dir_name() {
        let repos = vec![PathBuf::from("/home/user/my-project")];
        assert_eq!(workspace_name_from_repos(&repos), "my-project");
    }

    #[test]
    fn workspace_name_two_repos_joined_with_plus() {
        let repos = vec![PathBuf::from("/repos/alpha"), PathBuf::from("/repos/beta")];
        assert_eq!(workspace_name_from_repos(&repos), "alpha + beta");
    }

    #[test]
    fn workspace_name_three_repos_shows_overflow() {
        let repos = vec![
            PathBuf::from("/repos/alpha"),
            PathBuf::from("/repos/beta"),
            PathBuf::from("/repos/gamma"),
        ];
        // takes first 2, then "+N" for the rest
        let name = workspace_name_from_repos(&repos);
        assert!(name.contains("alpha"));
        assert!(name.contains("beta"));
        assert!(name.contains("+1"));
    }

    #[cfg(unix)]
    #[test]
    fn settings_file_and_new_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("rgitui_settings_mode_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("nested");
        let path = parent.join("settings.json");
        let settings = AppSettings::default();
        let mut base = serde_json::to_value(&settings).unwrap();
        store::save(&path, &settings, &mut base);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_creation_leaves_existing_directories_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("rgitui_settings_existing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        let child = shared.join("private");
        create_private_dir_all(&child).unwrap();
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::metadata(&child).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
