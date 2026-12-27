#[cfg(feature = "perf")]
mod heap_size;
mod menu;
mod paint;
mod refs;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    canvas, div, img, linear_color_stop, linear_gradient, point, px, uniform_list, App, Background,
    BorderStyle, Bounds, ClickEvent, ContentMask, Context, CursorStyle, ElementId, Entity,
    EventEmitter, FocusHandle, HighlightStyle, ListSizingBehavior, MouseButton, MouseDownEvent,
    MouseMoveEvent, ObjectFit, PathBuilder, Pixels, Point, Render, ScrollStrategy, SharedString,
    Size, StyledText, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::agents::agent_identity;
use rgitui_git::{compute_graph, CommitInfo, FileChangeKind, GraphEdge, GraphRow, ResetMode};
use rgitui_i18n::{key, t, Message};
use rgitui_settings::{
    AgentPattern, AppSettings, GraphDisplaySettings, GraphNodeStyle, GraphStyle, SettingsState,
};
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    shown_avatar_url, Badge, Button, ButtonSize, CheckState, Checkbox, ContextMenu,
    ContextMenuItem, EmptyState, EnterFrom, Icon, IconButton, IconName, IconSize, Label, LabelSize,
    MotionDuration, MotionExt, Scrollbar, Spinner, SpinnerSize, Tooltip,
};

use crate::menu::MenuContext;
use crate::paint::LaneChange;
pub use crate::refs::ref_chips;
use crate::refs::{ordered_row_refs, render_row_refs, row_refs_width, worktree_chip, ChipColors};

#[derive(Clone)]
pub struct AuthorColumnResize;
impl Render for AuthorColumnResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub struct DateColumnResize;
impl Render for DateColumnResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub struct GraphColumnResize;
impl Render for GraphColumnResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Widths of the graph's resizable columns.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ColumnWidths {
    author: f32,
    date: f32,
    /// The cap on the graph column, which is otherwise sized to its lanes.
    graph_max: f32,
}

impl ColumnWidths {
    fn from_settings(settings: &AppSettings) -> Self {
        Self {
            author: settings.author_column_width,
            date: settings.date_column_width,
            graph_max: settings.graph_column_max_width,
        }
    }

    fn write_to(self, settings: &mut AppSettings) {
        settings.author_column_width = self.author;
        settings.date_column_width = self.date;
        settings.graph_column_max_width = self.graph_max;
    }
}

/// What the graph was last laid out from.
struct GraphSource {
    /// The list as the workspace handed it over, before the author kind
    /// filter: held to recognise the same list when it is handed over again,
    /// and to filter again when the filter changes.
    commits: Arc<Vec<CommitInfo>>,
    graph_style: GraphStyle,
    author_kind_filter: AuthorKindFilter,
    agent_patterns: Arc<Vec<AgentPattern>>,
    /// [`GraphView::compute_commits_hash`] of the list and style, to recognise
    /// a new list with the same commits and refs.
    hash: u64,
}

impl GraphSource {
    /// Whether the list was laid out with this filter and these patterns.
    fn same_filter(&self, filter: AuthorKindFilter, agent_patterns: &[AgentPattern]) -> bool {
        self.author_kind_filter == filter && self.agent_patterns.as_slice() == agent_patterns
    }

    fn is_same_list(
        &self,
        commits: &Arc<Vec<CommitInfo>>,
        graph_style: GraphStyle,
        filter: AuthorKindFilter,
        agent_patterns: &[AgentPattern],
    ) -> bool {
        Arc::ptr_eq(&self.commits, commits)
            && self.graph_style == graph_style
            && self.same_filter(filter, agent_patterns)
    }
}

/// The text a commit row shows.
///
/// Built once per commit list, on the background thread alongside the lane
/// layout, so drawing a row clones reference-counted strings rather than
/// copying and formatting them for every row on every frame.
#[derive(Debug, Clone)]
struct CommitRowText {
    summary: SharedString,
    author: SharedString,
    author_email: SharedString,
    /// `Name <email>`: the author cell's tooltip, and its text while emails
    /// are shown.
    author_with_email: SharedString,
    /// Shown on the avatar's disc while it has no image.
    initials: SharedString,
    short_id: SharedString,
    /// The AI agent that wrote or co-wrote the commit, by its label.
    agent: Option<SharedString>,
}

impl CommitRowText {
    fn new(commit: &CommitInfo, agent_patterns: &[AgentPattern]) -> Self {
        Self {
            summary: commit.summary.clone().into(),
            author: commit.author.name.clone().into(),
            author_email: commit.author.email.clone().into(),
            author_with_email: format!("{} <{}>", commit.author.name, commit.author.email).into(),
            initials: author_initials(&commit.author.name).into(),
            short_id: commit.short_id.clone().into(),
            agent: commit_agent(commit, agent_patterns).map(SharedString::from),
        }
    }
}

/// The agent behind `commit`, if any. See [`agent_identity`].
fn commit_agent(commit: &CommitInfo, agent_patterns: &[AgentPattern]) -> Option<String> {
    agent_identity(
        &commit.author,
        &commit.committer,
        &commit.co_authors,
        agent_patterns,
    )
}

/// Which commits the graph lists, by who wrote them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AuthorKindFilter {
    #[default]
    All,
    /// Commits an AI agent wrote or co-wrote.
    Agents,
    /// Commits with no agent in them.
    Humans,
}

impl AuthorKindFilter {
    /// The next filter the header button cycles to.
    fn next(self) -> Self {
        match self {
            Self::All => Self::Agents,
            Self::Agents => Self::Humans,
            Self::Humans => Self::All,
        }
    }

    /// Whether a commit with `agent` passes.
    fn admits(self, agent: Option<&str>) -> bool {
        match self {
            Self::All => true,
            Self::Agents => agent.is_some(),
            Self::Humans => agent.is_none(),
        }
    }
}

/// `commits` narrowed by `filter`, with their row text, ready to lay out. The
/// list is handed back untouched when nothing is filtered out.
fn filter_by_author_kind(
    commits: &Arc<Vec<CommitInfo>>,
    filter: AuthorKindFilter,
    agent_patterns: &[AgentPattern],
) -> (Arc<Vec<CommitInfo>>, Vec<CommitRowText>) {
    let text: Vec<CommitRowText> = commits
        .iter()
        .map(|commit| CommitRowText::new(commit, agent_patterns))
        .collect();
    if filter == AuthorKindFilter::All {
        return (Arc::clone(commits), text);
    }
    let (kept, kept_text): (Vec<CommitInfo>, Vec<CommitRowText>) = commits
        .iter()
        .zip(text)
        .filter(|(_, text)| filter.admits(text.agent.as_deref()))
        .map(|(commit, text)| (commit.clone(), text))
        .unzip();
    (Arc::new(kept), kept_text)
}

/// Width of the hash column, at the default UI font size, for hashes
/// `sha_length` characters long (0 for the short form).
///
/// The hash is drawn in the code font at caption size; a monospace digit is
/// about 0.62em wide. The short form keeps the column at its old width.
fn hash_column_width(sha_length: u8) -> f32 {
    const CAPTION_PX: f32 = 12.0;
    const MONO_ADVANCE: f32 = 0.62;
    const PADDING: f32 = 14.0;
    let chars = if sha_length == 0 { 7 } else { sha_length };
    (f32::from(chars) * CAPTION_PX * MONO_ADVANCE + PADDING).max(SHORT_HASH_COLUMN_WIDTH)
}

/// The first letters of the first two words of `name`, upper-cased.
fn author_initials(name: &str) -> String {
    name.split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .collect::<String>()
        .to_uppercase()
}

/// Horizontal distance between neighbouring graph lanes.
const LANE_WIDTH: f32 = 20.0;
/// Space between the graph column's left edge and lane 0.
const GRAPH_PADDING_LEFT: f32 = 10.0;
/// Narrowest the graph column gets, wide enough for its header label.
const MIN_GRAPH_COLUMN_WIDTH: f32 = 80.0;
/// Widest the graph column's cap can be dragged.
const MAX_GRAPH_COLUMN_WIDTH: f32 = 2000.0;
/// Space from a row's left edge to the graph column: the 3px marker tab and
/// the 5px gap after it, matched by the header's 8px left padding.
const GRAPH_COLUMN_LEFT_INSET: f32 = 8.0;
/// Narrowest the message column gets squeezed before the graph gives way.
const MIN_MESSAGE_COLUMN_WIDTH: f32 = 200.0;
/// Width of the slot between the graph and the hash, which holds the
/// drag-to-rebase grip on commit rows and nothing in the header and the
/// pending-changes rows.
const GRIP_WIDTH: f32 = 16.0;
/// Space to the left of the author and date columns.
const COLUMN_GAP: f32 = 12.0;
/// Space right of the last column, under the scrollbar.
const ROW_PADDING_RIGHT: f32 = 8.0;
/// What a commit row spends outside its graph, message, author and date
/// columns: the paddings, the rebase grip and the hash column at its short
/// width. A wider hash column is taken off the panel width before the budget is
/// worked out.
const ROW_FIXED_WIDTH: f32 =
    GRAPH_COLUMN_LEFT_INSET + GRIP_WIDTH + SHORT_HASH_COLUMN_WIDTH + ROW_PADDING_RIGHT;
/// Width of the hash column showing short hashes, at the default font size.
const SHORT_HASH_COLUMN_WIDTH: f32 = 80.0;
/// The header's three 22px buttons. They sit over the right end of the last
/// column, so the rows need no empty strip under them.
const HEADER_BUTTONS_WIDTH: f32 = 3.0 * 22.0;
/// Room for a column's label beside the header's buttons.
const LAST_COLUMN_LABEL_WIDTH: f32 = 44.0;
/// Narrowest the author and date columns can be dragged.
const MIN_META_COLUMN_WIDTH: f32 = 50.0;
/// Within how many rows of the end of the list the next page of history is
/// asked for, so that scrolling on rarely has to wait for it.
const LOAD_AHEAD_ROWS: usize = 40;
/// Height of a commit row and of the header, at the default UI font size.
const ROW_HEIGHT: f32 = 32.0;
const HEADER_HEIGHT: f32 = 26.0;
/// Height of the search bar under the header: the compact search field's 24px
/// with room above and below it, so the field's border does not touch the
/// bar's edges.
const SEARCH_BAR_HEIGHT: f32 = 34.0;
/// How often relative dates are redrawn while the graph is on screen.
const DATE_TICK: Duration = Duration::from_secs(60);
/// How far from the right edge of a clipped graph column lanes start fading.
const GRAPH_FADE_WIDTH: f32 = 2.0 * LANE_WIDTH;
/// Thickness of the lines between commits.
const GRAPH_EDGE_STROKE: f32 = 2.0;
/// How long the lanes on screen must stay narrower before the column shrinks
/// to fit them. Growing is immediate; shrinking waits for scrolling to settle
/// so the columns to the right don't shift back and forth mid-scroll.
const GRAPH_SHRINK_DELAY: Duration = Duration::from_millis(400);

/// Horizontal centre of `lane` within the graph column.
fn lane_center_x(lane: usize) -> f32 {
    lane as f32 * LANE_WIDTH + LANE_WIDTH / 2.0 + GRAPH_PADDING_LEFT
}

/// How many lanes a commit row draws into: its own active lanes, its node, and
/// any lane an edge comes in from. A row's `lane_count` alone can be smaller
/// than the lanes it paints, because a lane that merges in on this row is
/// already freed by the time the count is taken.
fn row_lane_extent(row: &GraphRow) -> usize {
    row.edges
        .iter()
        .map(|edge| edge.from_lane.max(edge.to_lane) + 1)
        .chain([row.lane_count, row.node_lane + 1])
        .max()
        .unwrap_or(1)
}

/// How many lanes the list rows in `range` draw into, worktree rows included.
fn lanes_in_view(
    range: Range<usize>,
    graph_rows: &[GraphRow],
    virtual_rows_prefix: &[usize],
    worktree_positions: &[WorktreeRowPosition],
) -> usize {
    range
        .map(|list_index| {
            if let Some(position) = worktree_positions
                .iter()
                .find(|position| position.list_index == list_index)
            {
                let head_extent = position
                    .commit_index
                    .and_then(|commit_index| graph_rows.get(commit_index))
                    .map_or(0, row_lane_extent);
                let parent_extent = position.parent_lane.map_or(0, |lane| lane + 1);
                return head_extent.max(parent_extent).max(position.node_lane + 1);
            }
            let virtual_rows_above = virtual_rows_prefix.get(list_index).copied().unwrap_or(0);
            graph_rows
                .get(list_index - virtual_rows_above)
                .map_or(0, row_lane_extent)
        })
        .max()
        .unwrap_or(0)
        .max(1)
}

/// Width the graph column needs to show `lanes` lanes: one lane of slack on
/// the right for the avatar overhang, plus the left padding.
fn natural_graph_column_width(lanes: usize) -> f32 {
    (lanes as f32 + 1.0) * LANE_WIDTH + GRAPH_PADDING_LEFT
}

/// Width of the graph column: what `lanes` need, never wider than
/// `max_width` and never narrower than the header label.
fn graph_column_width(lanes: usize, max_width: f32) -> f32 {
    natural_graph_column_width(lanes)
        .min(max_width)
        .max(MIN_GRAPH_COLUMN_WIDTH)
}

/// Lanes the graph column keeps room for while fewer are on screen.
///
/// The column follows the lanes on screen, so with room for only two or three
/// every branch that scrolled into view pushed the hash and message columns to
/// the right and the next scroll pulled them back. A history that stays within
/// this many lanes now never moves them.
const RESERVED_GRAPH_LANES: usize = 5;

/// Width the graph column is drawn at: room for [`RESERVED_GRAPH_LANES`] when
/// `max_width` allows it, and for `lanes` beyond that.
///
/// Only the column as drawn reserves the room. Whether the author and date
/// columns fit is decided on [`graph_column_width`], so a narrow panel does
/// not give them up for lanes it is not showing.
fn reserved_graph_column_width(lanes: usize, max_width: f32) -> f32 {
    graph_column_width(lanes.max(RESERVED_GRAPH_LANES), max_width)
}

/// The widest the graph column can be in a panel `panel_width` wide while the
/// message column keeps its minimum, or `None` before the panel has been laid
/// out. `author_width` and `date_width` are `None` for hidden columns.
fn graph_width_budget(
    panel_width: f32,
    author_width: Option<f32>,
    date_width: Option<f32>,
    show_message: bool,
) -> Option<f32> {
    if panel_width <= 0.0 {
        return None;
    }
    // Each column's margins, as laid out in the header and the rows.
    let column = |width: Option<f32>| width.map_or(0.0, |width| COLUMN_GAP + width);
    let (author, date) = (column(author_width), column(date_width));
    let message = if show_message {
        MIN_MESSAGE_COLUMN_WIDTH
    } else {
        0.0
    };
    Some(panel_width - ROW_FIXED_WIDTH - author - date - message)
}

/// Which of the author and date columns fit beside the subject in a panel
/// `panel_width` wide with a graph column `graph_width` wide, as
/// `(show_author, show_date)`. `author_width` and `date_width` are `None` for
/// columns the user has hidden; they stay hidden.
///
/// The subject keeps [`MIN_MESSAGE_COLUMN_WIDTH`]: the author column goes
/// first, then the date, both of which the detail panel shows anyway. Before
/// the panel has been laid out nothing is hidden.
fn fit_meta_columns(
    panel_width: f32,
    graph_width: f32,
    show_message: bool,
    author_width: Option<f32>,
    date_width: Option<f32>,
) -> (bool, bool) {
    let (mut author, mut date) = (author_width, date_width);
    if panel_width <= 0.0 || !show_message {
        return (author.is_some(), date.is_some());
    }
    let room = |author: Option<f32>, date: Option<f32>| {
        graph_width_budget(panel_width, author, date, true).unwrap_or(f32::MAX) - graph_width
    };
    if room(author, date) < 0.0 {
        author = None;
    }
    if room(author, date) < 0.0 {
        date = None;
    }
    (author.is_some(), date.is_some())
}

/// Width of the author or date column while its left edge is dragged to
/// `pointer_x`. Its right edge stays at `right`, as the columns are laid out from
/// the right and the message column gives way, so nothing here depends on the
/// width the column has now: holding the pointer still changes nothing.
fn dragged_column_width(right: f32, pointer_x: f32, widest: f32) -> f32 {
    // The handle sits in the middle of the gap beside the column.
    (right - pointer_x - COLUMN_GAP / 2.0)
        .clamp(MIN_META_COLUMN_WIDTH, widest.max(MIN_META_COLUMN_WIDTH))
}

/// Whether `summary` may not fit in `width`, at the default UI font size.
///
/// An estimate, used only to offer the full subject on hover where it is
/// worth having: it errs towards offering it.
fn subject_may_be_cut(summary: &str, width: f32) -> bool {
    const NARROW_CHAR: f32 = 5.6;
    const WIDE_CHAR: f32 = 13.0;
    let needed: f32 = summary
        .chars()
        .map(|c| if c.is_ascii() { NARROW_CHAR } else { WIDE_CHAR })
        .sum();
    needed > width
}

/// Where a row's node is drawn, and whether it was pinned there.
///
/// A node whose lane is cut off by the column's right edge is drawn at the
/// last position that still fits it, so the commit stays visible.
fn node_center_x(lane: usize, column_width: f32) -> (f32, bool) {
    let x = lane_center_x(lane);
    let last_x = column_width - LANE_WIDTH;
    if x > last_x {
        (last_x, true)
    } else {
        (x, false)
    }
}

/// Opacity of a line at `x` in a clipped graph column: full away from the
/// right edge, fading over the last [`GRAPH_FADE_WIDTH`] so the cut reads as
/// "more to the right" rather than as the graph ending.
fn clipped_lane_alpha(x: f32, column_width: f32) -> f32 {
    let fade_start = column_width - GRAPH_FADE_WIDTH;
    if x <= fade_start {
        1.0
    } else {
        let remaining = (1.0 - (x - fade_start) / GRAPH_FADE_WIDTH).max(0.0);
        0.25 + 0.75 * remaining
    }
}

/// Opacity along a line spanning `from_x` to `to_x` in a clipped graph column,
/// as `(position, alpha)` stops. Positions run 0.0 to 1.0 across the part of the
/// line inside the column, left to right, because that is the extent a masked
/// path's gradient covers.
fn clipped_line_stops(from_x: f32, to_x: f32, column_width: f32) -> [(f32, f32); 2] {
    let left = from_x.min(to_x);
    let right = from_x.max(to_x).min(column_width);
    let span = right - left;
    if span <= 0.0 {
        let alpha = clipped_lane_alpha(left, column_width);
        return [(0.0, alpha), (1.0, alpha)];
    }
    let fade_start = (column_width - GRAPH_FADE_WIDTH).clamp(left, right);
    [fade_start, right].map(|x| ((x - left) / span, clipped_lane_alpha(x, column_width)))
}

/// What to paint a line in a clipped graph column with. A path takes one
/// background, so a line that reaches the fade needs a gradient: an opacity
/// picked for the whole path would either cut off abruptly at the column's
/// edge or dim the part still well inside it.
fn clipped_line_background(
    color: gpui::Hsla,
    from_x: f32,
    to_x: f32,
    column_width: f32,
) -> Background {
    let [(start, start_alpha), (end, end_alpha)] = clipped_line_stops(from_x, to_x, column_width);
    if start_alpha == end_alpha {
        return color.opacity(start_alpha).into();
    }
    linear_gradient(
        90.0,
        linear_color_stop(color.opacity(start_alpha), start),
        linear_color_stop(color.opacity(end_alpha), end),
    )
}

/// Whether any of `edge` lands inside a graph column `column_width` wide. An
/// edge wholly past the right edge would be built and then masked away, and in
/// a wide history that is most of a row's edges.
fn edge_reaches_column(edge: &GraphEdge, column_width: f32) -> bool {
    lane_center_x(edge.from_lane.min(edge.to_lane)) - GRAPH_EDGE_STROKE / 2.0 < column_width
}

/// An 8px drag strip over the edge of a header column, with a line down its
/// middle that shows on hover and stays lit while the column is being dragged,
/// as the panel resize handles do. The caller places it.
fn column_resize_handle(id: &'static str, line: gpui::Hsla) -> gpui::Stateful<gpui::Div> {
    rgitui_ui::resize_handle(id, gpui::Axis::Horizontal, 8., None, line)
        .absolute()
        .top_0()
        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
            cx.stop_propagation()
        })
}

/// The content mask that keeps a graph cell's painting inside its cell.
///
/// The top and bottom are clipped as well as the sides. Lines used to run a few
/// pixels into the neighbouring rows to join them, but anything a row paints
/// past its bounds chains gpui's draw order onto the next row, which stops the
/// curves of different rows sharing a draw call (see `paint`). Lanes are
/// unrounded quads, which the shader does not antialias, so lane segments in
/// adjacent rows meet without a seam and need no overlap.
fn graph_cell_mask(bounds: Bounds<Pixels>) -> ContentMask<Pixels> {
    ContentMask { bounds }
}

/// Which dot a commit gets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NodeKind {
    Head,
    Merge,
    Normal,
}

/// How a row draws one of its edges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeShape {
    /// A straight vertical line: a lane passing through, or the node's own
    /// line continuing down to its parent on the same lane.
    Straight,
    /// A line arriving at the top of the row on another lane and bending
    /// into the node.
    IntoNode,
    /// A line leaving the node and bending down to another lane, which it
    /// reaches at the bottom of the row.
    OutOfNode,
}

/// Where one edge runs inside its row: which lane it occupies at the top and
/// bottom edges of the row, if it touches them. A line that touches the
/// bottom at a lane has to be met at the top of the next row at that lane;
/// anything else is a gap or a stub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EdgeStroke {
    shape: EdgeShape,
    /// The lane the line crosses the row's top edge on, or `None` when it
    /// starts at the node.
    top_lane: Option<usize>,
    /// The lane the line crosses the row's bottom edge on, or `None` when it
    /// ends at the node.
    bottom_lane: Option<usize>,
}

/// The painter's reading of `edge` in a row whose node is on `node_lane`.
/// Mirrors [`GraphRow::edge_exit_lane`], which the layout keeps continuous.
fn edge_stroke(edge: &GraphEdge, node_lane: usize) -> EdgeStroke {
    let leaves_node = edge.from_lane == node_lane;
    let shape = if edge.from_lane == edge.to_lane {
        EdgeShape::Straight
    } else if leaves_node {
        EdgeShape::OutOfNode
    } else {
        EdgeShape::IntoNode
    };
    EdgeStroke {
        shape,
        top_lane: (!leaves_node).then_some(edge.from_lane),
        bottom_lane: (shape != EdgeShape::IntoNode).then_some(edge.to_lane),
    }
}

/// Diameter of the author avatar drawn on a commit's node, at scale 1, with
/// the ring around it in the lane's colour.
const GRAPH_AVATAR_SIZE: f32 = 26.0;
/// Thickness of that ring.
const GRAPH_AVATAR_RING: f32 = 2.0;

/// Thickness of the ring around HEAD's avatar.
const HEAD_HALO_STROKE: f32 = 1.5;
/// Thickness of the dashed ring of a pending-changes node.
const PENDING_RING_STROKE: f32 = 1.5;
/// Size of the pencil inside a pending-changes node, at scale 1.
const PENDING_ICON_SIZE: f32 = 12.0;
/// The rem the sizes in this file are given for.
const BASE_REM: f32 = 16.0;

/// Radius, to the middle of its stroke, of the ring around HEAD's avatar: a
/// hairline of background outside the avatar's own ring.
fn head_avatar_halo_radius(scale: f32) -> f32 {
    (GRAPH_AVATAR_SIZE / 2.0 + 1.75) * scale
}

/// Outer radius of a pending-changes node, which is a little smaller than the
/// commits it hangs from.
fn pending_node_radius(avatars: bool, scale: f32) -> f32 {
    scale * if avatars { 11.0 } else { 8.5 }
}

/// Where the avatar on a node sits inside its graph cell, as
/// `(left, top, size)` relative to the cell's origin.
///
/// The avatar is centred on the node, and the node is never closer than
/// [`LANE_WIDTH`] to either edge of the column (lane 0 is padded in, a lane
/// past the right edge is pinned in), so the avatar always lies inside the
/// cell: nothing a row paints may leave its bounds.
fn graph_avatar_bounds(node_x: f32, row_height: f32, scale: f32) -> (f32, f32, f32) {
    let size = GRAPH_AVATAR_SIZE * scale;
    (node_x - size / 2.0, (row_height - size) / 2.0, size)
}

/// Radius of the row-background disc painted under a node to clear the lines
/// that end at it from inside its halo, or `None` when the node has no halo and
/// its own dot covers them.
///
/// Sized to the halo's outer edge, never the whole row: a wide disc cut a gap
/// into the node's own lane above and below the dot.
fn node_clear_radius(kind: NodeKind, scale: f32) -> Option<f32> {
    match kind {
        NodeKind::Head => Some(scale * 5.5 + 4.0 * scale + 1.25),
        NodeKind::Merge => Some(scale * 5.0 + 2.5 + 0.75),
        NodeKind::Normal => None,
    }
}

/// Covers the lines under a node with the row's own background. Row colours are
/// tints over the panel, so the panel's goes on first.
fn clear_node(
    window: &mut Window,
    center: Point<Pixels>,
    radius: Pixels,
    panel_bg: gpui::Hsla,
    row_bg: gpui::Hsla,
) {
    paint::paint_disc(window, center, radius, panel_bg);
    if row_bg != panel_bg {
        paint::paint_disc(window, center, radius, row_bg);
    }
}

/// Paints a commit's dot: HEAD is larger with a glow, a merge has an outer
/// ring, and any other commit is a plain filled circle.
fn paint_node_dot(
    window: &mut Window,
    center: Point<Pixels>,
    kind: NodeKind,
    scale: f32,
    color: gpui::Hsla,
) {
    let radius = scale
        * match kind {
            NodeKind::Head => 5.5,
            NodeKind::Merge => 5.0,
            NodeKind::Normal => 4.0,
        };
    let halo = match kind {
        NodeKind::Head => Some((radius + 4.0 * scale, px(2.5), 0.35)),
        NodeKind::Merge => Some((radius + 2.5, px(1.5), 0.6)),
        NodeKind::Normal => None,
    };
    paint::paint_disc(window, center, px(radius), color);
    if let Some((halo_radius, stroke, alpha)) = halo {
        paint::paint_ring(
            window,
            center,
            px(halo_radius),
            stroke,
            gpui::Hsla { a: alpha, ..color },
            BorderStyle::Solid,
        );
    }
}

/// Paints a straight stretch of lane. Most of a wide graph is these, and a quad
/// skips the binning and per-pixel coverage a path goes through.
fn paint_vertical_lane(
    window: &mut Window,
    x: Pixels,
    top: Pixels,
    bottom: Pixels,
    background: impl Into<Background>,
) {
    let half_stroke = px(GRAPH_EDGE_STROKE / 2.0);
    window.paint_quad(gpui::fill(
        Bounds::from_corners(point(x - half_stroke, top), point(x + half_stroke, bottom)),
        background,
    ));
}

/// A small right-pointing chevron beside a pinned node, marking that the
/// commit's real lane lies beyond the column's edge.
fn paint_pinned_marker(window: &mut Window, center: Point<Pixels>, color: gpui::Hsla) {
    let left = center.x + px(14.0);
    let mut chevron = PathBuilder::stroke(px(1.5));
    chevron.move_to(point(left, center.y - px(4.0)));
    chevron.line_to(point(left + px(4.0), center.y));
    chevron.line_to(point(left, center.y + px(4.0)));
    if let Ok(built) = chevron.build() {
        window.paint_path(built, color);
    }
}

/// Width of the commit graph context menu.
const CONTEXT_MENU_WIDTH: f32 = 200.0;

/// Events emitted by the graph view.
#[derive(Debug, Clone)]
pub enum GraphViewEvent {
    CommitSelected(git2::Oid),
    /// The set of selected commits changed. Emitted alongside `CommitSelected`
    /// for a single selection, and on its own while a multi-selection is built,
    /// so command availability can follow without a diff being recomputed.
    SelectionChanged,
    CherryPick(git2::Oid),
    RevertCommit(git2::Oid),
    CreateBranchAtCommit(git2::Oid),
    /// Check out a branch on the commit the menu was opened on.
    CheckoutBranch(String),
    /// Merge a branch on that commit into the checkout in view.
    MergeBranch(String),
    /// Check out the commit itself, detaching HEAD ("Checkout commit").
    CheckoutCommit(git2::Oid),
    /// The commit was double-clicked: check out the local branch that points at
    /// it, or the commit itself when none does.
    CommitActivated(git2::Oid),
    CopyCommitSha(String),
    CopyCommitMessage(String),
    CopyAuthorName(String),
    CopyDate(String),
    /// Open this commit on GitHub (or compatible host).
    ViewOnGithub(git2::Oid),
    CreateTagAtCommit(git2::Oid),
    ResetToCommit(git2::Oid, ResetMode),
    /// Request to load more commits beyond the current set.
    LoadMoreCommits,
    /// A commit asked for is not loaded, and history is being paged for it. The
    /// workspace finds out whether it can be reached at all, and calls
    /// [`GraphView::abandon_reveal`] when it cannot.
    RevealingUnloaded(git2::Oid),
    /// A commit asked for is nowhere in the history the graph shows.
    RevealFailed(git2::Oid),
    /// Toggle "My Commits" filter — show only commits authored by the current user.
    ToggleMyCommits,
    /// A worktree node row was selected.
    WorktreeNodeSelected {
        worktree_path: PathBuf,
        name: String,
    },
    /// Read the repository again, after it could not be read.
    RetryLoad,
    /// Mark commit as "good" during bisect.
    BisectGood(git2::Oid),
    /// Mark commit as "bad" during bisect.
    BisectBad(git2::Oid),
    /// Open interactive rebase on the commits after this one, which becomes the
    /// base and is not rewritten — `git rebase -i <commit>`. The commits from
    /// HEAD back to it are listed for the user to reorder, squash, fixup,
    /// reword or drop.
    InteractiveRebase(git2::Oid),
    /// Change the message of an unpushed commit by rewriting it and the commits
    /// after it on the current branch.
    ChangeCommitMessage(git2::Oid),
    /// Squash the selected commits together. The workspace validates the
    /// selection and pre-fills the interactive rebase dialog, or explains why it
    /// cannot — the same path the `graph::SquashSelected` keystroke takes, so the
    /// two cannot disagree.
    SquashSelected,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorktreeGraphInfo {
    pub name: String,
    pub is_current: bool,
    pub head_oid: Option<git2::Oid>,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub combined_breakdown: HashMap<FileChangeKind, usize>,
    pub worktree_path: PathBuf,
    /// Checked-out branch, or `None` when HEAD is detached.
    pub branch: Option<String>,
    pub head_detached: bool,
}

#[derive(Clone, Debug)]
struct WorktreeRowPosition {
    worktree_idx: usize,
    list_index: usize,
    commit_index: Option<usize>,
    /// Lane occupied by the virtual pending-changes node.
    node_lane: usize,
    /// Lane occupied by the worktree's HEAD commit. `None` for unborn or
    /// out-of-window worktrees that cannot be anchored to a visible commit.
    parent_lane: Option<usize>,
    color_index: usize,
}

/// State for the right-click context menu.
struct ContextMenuState {
    /// The commit that was right-clicked. Not its row: a commit made or
    /// fetched while the menu is open moves the rows under it.
    oid: git2::Oid,
    /// Window position of the press that opened it. The menu opens there and
    /// is kept inside the window.
    position: Point<Pixels>,
}

const DRAG_THRESHOLD: Pixels = px(6.);

fn drag_threshold_exceeded(start: Point<Pixels>, current: Point<Pixels>) -> bool {
    (current.x - start.x).abs() >= DRAG_THRESHOLD || (current.y - start.y).abs() >= DRAG_THRESHOLD
}

/// Case-insensitive substring matching without allocating a lowercase copy for
/// every commit field on the common ASCII path.
fn contains_case_insensitive(haystack: &str, lowercase_needle: &str) -> bool {
    if lowercase_needle.is_ascii() {
        let needle = lowercase_needle.as_bytes();
        return needle.is_empty()
            || haystack
                .as_bytes()
                .windows(needle.len())
                .any(|candidate| candidate.eq_ignore_ascii_case(needle));
    }
    haystack.to_lowercase().contains(lowercase_needle)
}

/// Whether `query` can be the start of a commit hash, at the length git asks
/// for before it takes one.
fn is_hash_prefix(query: &str) -> bool {
    (4..=40).contains(&query.len()) && query.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `oid` starts with the lowercase hexadecimal digits `prefix`,
/// without writing the hash out.
fn oid_starts_with(oid: &git2::Oid, prefix: &str) -> bool {
    let digits = oid
        .as_bytes()
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf]);
    prefix.len() <= 40
        && prefix
            .bytes()
            .zip(digits)
            .all(|(c, digit)| (c as char).to_digit(16) == Some(u32::from(digit)))
}

/// Where `lowercase_needle` occurs in `text`, ignoring case, to mark in a row.
/// Empty when changing the case of `text` moves its bytes, so that a mark never
/// lands beside what it is for.
fn match_ranges(text: &str, lowercase_needle: &str) -> Vec<Range<usize>> {
    if lowercase_needle.is_empty() {
        return Vec::new();
    }
    let lowercase = text.to_lowercase();
    if lowercase.len() != text.len() {
        return Vec::new();
    }
    lowercase
        .match_indices(lowercase_needle)
        .map(|(start, found)| start..start + found.len())
        .filter(|range| text.is_char_boundary(range.start) && text.is_char_boundary(range.end))
        .collect()
}

/// Indices of the commits whose summary, message, author name, author email or
/// short SHA contains `lowercase_query`, ignoring case. The summary is checked
/// as well as the message because a subject wrapped over several lines is
/// joined with spaces there and keeps its line breaks in the message, so a
/// phrase that crosses the wrap is found only in the summary. A query that can
/// be the start of a hash also finds the commit it names, however much of the
/// hash was pasted.
fn search_commits(commits: &[CommitInfo], lowercase_query: &str) -> Vec<usize> {
    let hash = is_hash_prefix(lowercase_query).then_some(lowercase_query);
    commits
        .iter()
        .enumerate()
        .filter(|(_, commit)| {
            hash.is_some_and(|hash| oid_starts_with(&commit.oid, hash))
                || contains_case_insensitive(&commit.summary, lowercase_query)
                || contains_case_insensitive(&commit.message, lowercase_query)
                || contains_case_insensitive(&commit.author.name, lowercase_query)
                || contains_case_insensitive(&commit.author.email, lowercase_query)
                || contains_case_insensitive(&commit.short_id, lowercase_query)
        })
        .map(|(index, _)| index)
        .collect()
}

/// Lay out dirty worktree pseudo-nodes relative to the already-computed commit
/// graph.
///
/// A worktree is a child of its HEAD commit, not an inline row in an existing
/// child-to-parent path. It may reuse the HEAD lane only when the HEAD has no
/// visible incoming child and no earlier worktree has claimed that lane. In
/// every other case it gets the first lane beyond those its HEAD row draws and
/// carries an explicit edge back to `parent_lane`.
///
/// The side lane is local to the row rather than beyond the whole graph, so a
/// worktree near the top of a wide history doesn't sit far off to the right of
/// everything around it.
///
/// A worktree with no loaded HEAD commit — unborn, or on a commit further back
/// than the loaded history — has nothing to hang from and sits above the first
/// commit. Those rows draw no edge to keep apart, so they share one lane.
fn compute_worktree_row_positions(
    commits: &[CommitInfo],
    graph_rows: &[GraphRow],
    worktree_infos: &[WorktreeGraphInfo],
) -> Vec<WorktreeRowPosition> {
    let visible_commit_count = commits.len().min(graph_rows.len());
    let mut anchored = Vec::new();
    let mut orphan_indices = Vec::new();

    for (worktree_idx, info) in worktree_infos.iter().enumerate() {
        let anchored_position = info.head_oid.and_then(|oid| {
            let commit_index = commits.iter().position(|commit| commit.oid == oid)?;
            let graph_row = graph_rows.get(commit_index)?;
            Some((
                commit_index,
                WorktreeRowPosition {
                    worktree_idx,
                    list_index: 0,
                    commit_index: Some(commit_index),
                    node_lane: graph_row.node_lane,
                    parent_lane: Some(graph_row.node_lane),
                    color_index: graph_row.node_color,
                },
            ))
        });

        if let Some(position) = anchored_position {
            anchored.push(position);
        } else {
            orphan_indices.push(worktree_idx);
        }
    }

    // Placement follows commit order. When several worktrees share one HEAD,
    // prefer the current worktree for the natural lane when that lane is free.
    anchored.sort_by(|(commit_a, position_a), (commit_b, position_b)| {
        let current_a = worktree_infos[position_a.worktree_idx].is_current;
        let current_b = worktree_infos[position_b.worktree_idx].is_current;
        commit_a
            .cmp(commit_b)
            .then_with(|| current_b.cmp(&current_a))
    });

    // A row's lane extent is a count, so it is also the first lane the row
    // leaves unused.
    let mut claimed_head_lanes = HashSet::new();
    for (commit_index, position) in &mut anchored {
        let graph_row = &graph_rows[*commit_index];
        let has_real_incoming = graph_row.has_incoming
            || graph_row.edges.iter().any(|edge| {
                edge.from_lane != graph_row.node_lane && edge.to_lane == graph_row.node_lane
            });
        let is_first_worktree_for_head = claimed_head_lanes.insert(*commit_index);

        if has_real_incoming || !is_first_worktree_for_head {
            let side_lane = row_lane_extent(graph_row).max(1);
            position.node_lane = side_lane;
            position.color_index = side_lane;
        }
    }

    let mut positions = Vec::with_capacity(anchored.len() + orphan_indices.len());
    // Unanchored rows sit above the first commit, all in the first lane that
    // commit's row leaves unused: a lane each would widen the graph by one for
    // every stale worktree. Each keeps a colour of its own, since they are
    // different lines of history.
    let unanchored_lane = graph_rows.first().map_or(1, row_lane_extent).max(1);
    for (list_index, worktree_idx) in orphan_indices.into_iter().enumerate() {
        positions.push(WorktreeRowPosition {
            worktree_idx,
            list_index,
            commit_index: None,
            node_lane: unanchored_lane,
            parent_lane: None,
            color_index: unanchored_lane + list_index,
        });
    }

    // Place each virtual row immediately above its HEAD commit. Rows sharing a
    // HEAD stack in input priority order, but remain sibling pseudo-nodes.
    // Each virtual row shifts every later commit down by one, so a commit's list
    // index is its own index plus the number of virtual rows placed before it.
    for (virtual_rows_before, (commit_index, mut position)) in (positions.len()..).zip(anchored) {
        debug_assert!(commit_index < visible_commit_count);
        position.list_index = commit_index + virtual_rows_before;
        positions.push(position);
    }

    positions.sort_by_key(|position| position.list_index);
    positions
}

/// The HEAD of a worktree that is on a commit the graph has not loaded.
#[derive(Clone, Debug, PartialEq)]
struct UnloadedHead {
    oid: git2::Oid,
    /// Abbreviated like the loaded commits' hashes.
    short_id: SharedString,
}

/// The HEAD commit of a worktree row that could not be hung from a loaded
/// commit, or `None` when the row is anchored or the worktree has no commit.
///
/// Nothing is reported before the first commits arrive: until then every HEAD
/// is unloaded, and the rows would flash a hash and a note on every open.
fn unloaded_worktree_head(
    position: &WorktreeRowPosition,
    info: &WorktreeGraphInfo,
    commits: &[CommitInfo],
) -> Option<UnloadedHead> {
    if position.commit_index.is_some() {
        return None;
    }
    let oid = info.head_oid?;
    let hash_length = commits.first()?.short_id.len().clamp(4, 40);
    let mut short_id = oid.to_string();
    short_id.truncate(hash_length);
    Some(UnloadedHead {
        oid,
        short_id: short_id.into(),
    })
}

/// How opaque the stub under an unloaded worktree's node starts out. It fades
/// towards the bottom of the row: the line goes on, further down than the
/// graph has loaded.
const UNLOADED_HEAD_STUB_ALPHA: f32 = 0.9;
/// What is left of the stub at the row's bottom edge. The stub is only the few
/// pixels between the node's rings and that edge, so it thins out rather than
/// vanishing, and still stops short of reading as a line cut off.
const UNLOADED_HEAD_STUB_END_ALPHA: f32 = 0.15;

/// How readily the "commit not loaded" note shrinks next to the row's title,
/// which shrinks at 1: enough that the note is gone before the title loses
/// more than a few pixels.
const UNLOADED_NOTE_SHRINK: f32 = 1000.0;

/// Extend every real graph lane across a virtual worktree row. When the
/// worktree uses a side lane, the HEAD lane itself must also pass through so
/// the real child path is not consumed by the pseudo-node.
fn worktree_pass_through_edges(
    position: &WorktreeRowPosition,
    graph_rows: &[GraphRow],
) -> Vec<GraphEdge> {
    let Some(graph_row) = position
        .commit_index
        .and_then(|commit_index| graph_rows.get(commit_index))
    else {
        return Vec::new();
    };

    let mut edges: Vec<GraphEdge> = graph_row
        .edges
        .iter()
        .filter(|edge| {
            let crosses_worktree =
                edge.from_lane == edge.to_lane || edge.to_lane == graph_row.node_lane;
            crosses_worktree
                && edge.from_lane != graph_row.node_lane
                && edge.from_lane != position.node_lane
        })
        .cloned()
        .collect();

    if position
        .parent_lane
        .is_some_and(|parent_lane| parent_lane != position.node_lane)
        && !edges.iter().any(|edge| {
            position.parent_lane == Some(edge.from_lane) && edge.from_lane == edge.to_lane
        })
    {
        let parent_lane = position.parent_lane.unwrap_or(graph_row.node_lane);
        edges.push(GraphEdge {
            from_lane: parent_lane,
            to_lane: parent_lane,
            color_index: graph_row.node_color,
            is_merge: false,
        });
    }

    edges
}

fn worktree_targets_commit_immediately_above(
    positions: &[WorktreeRowPosition],
    list_index: usize,
    commit_index: usize,
) -> bool {
    list_index > 0
        && positions.iter().any(|position| {
            position.list_index == list_index - 1 && position.commit_index == Some(commit_index)
        })
}

/// The commit index displayed at `list_index`, or `None` when that row is a
/// virtual worktree row.
///
/// `worktree_rows` is the ascending list of rows occupied by worktree
/// pseudo-nodes: each one shifts every commit below it down by one.
fn commit_index_for_row(worktree_rows: &[usize], list_index: usize) -> Option<usize> {
    if worktree_rows.binary_search(&list_index).is_ok() {
        return None;
    }
    let virtual_rows_above = worktree_rows.partition_point(|row| *row < list_index);
    Some(list_index - virtual_rows_above)
}

/// The row `commit_index` is displayed at, or `None` when it is outside the
/// window of commits that have a computed graph row.
///
/// The inverse of [`commit_index_for_row`]. `worktree_rows` must be ascending;
/// a worktree row sitting at or above the commit's own row pushes it down, and
/// because the rows are distinct and sorted, `row - ordinal` is non-decreasing —
/// so a single pass is enough.
fn row_for_commit_index(
    worktree_rows: &[usize],
    commit_count: usize,
    commit_index: usize,
) -> Option<usize> {
    if commit_index >= commit_count {
        return None;
    }
    let mut row = commit_index;
    for worktree_row in worktree_rows {
        if *worktree_row <= row {
            row += 1;
        }
    }
    Some(row)
}

/// A commit to select and scroll to once the page of history holding it loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingScroll {
    oid: git2::Oid,
    /// Scroll to the pending-changes rows that hang from the commit rather
    /// than to the commit itself, which would leave them just out of view.
    show_worktree_rows: bool,
}

/// The list row to scroll to so the commit at `commit_list_index` is shown
/// together with the pending-changes rows hanging from it. Those rows sit
/// directly above their HEAD commit, so the first of them is that many up.
fn first_row_hanging_from(
    positions: &[WorktreeRowPosition],
    commit_index: usize,
    commit_list_index: usize,
) -> usize {
    let hanging = positions
        .iter()
        .filter(|position| position.commit_index == Some(commit_index))
        .count();
    commit_list_index.saturating_sub(hanging)
}

/// The row at the top of the list, by what it shows.
enum TopRow {
    Commit(git2::Oid),
    Worktree(PathBuf),
}

/// How many rows a page key moves by in a list `viewport` high.
fn page_rows(viewport: f32, row_height: f32) -> usize {
    ((viewport / row_height) as usize).saturating_sub(1).max(1)
}

/// What a pending scroll should do now that a commit list has been applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingScrollStep {
    /// The commit is loaded at this commit index.
    Reveal(usize),
    /// Every commit is loaded and it is not among them.
    Abandon,
    /// Ask for the next page.
    LoadMore,
}

fn pending_scroll_step(
    pending: PendingScroll,
    commits: &[CommitInfo],
    all_commits_loaded: bool,
) -> PendingScrollStep {
    if let Some(index) = commits.iter().position(|commit| commit.oid == pending.oid) {
        PendingScrollStep::Reveal(index)
    } else if all_commits_loaded {
        PendingScrollStep::Abandon
    } else {
        PendingScrollStep::LoadMore
    }
}

/// The set of commits selected in the graph, plus the anchor a range extension
/// grows from.
///
/// Members are *commit* indices, never list indices, so a virtual worktree row
/// can never join the selection and inserting or removing one leaves it alone.
/// The set is arbitrary rather than a single range: ctrl-click punches holes in
/// it, and operations that need a contiguous run (squash, for one) validate that
/// for themselves and explain the failure.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CommitSelection {
    indices: std::collections::BTreeSet<usize>,
    anchor: Option<usize>,
    /// The selection as it stood when the anchor was last set. A range extension
    /// unions the anchor range onto this, so extending again *replaces* the
    /// previous range instead of accumulating every row the cursor passed over.
    anchor_base: std::collections::BTreeSet<usize>,
}

impl CommitSelection {
    /// A selection restored from commit indices, e.g. after the commit list was
    /// reloaded and the previous members were looked up again by OID.
    fn from_parts(indices: impl IntoIterator<Item = usize>, anchor: Option<usize>) -> Self {
        let indices: std::collections::BTreeSet<usize> = indices.into_iter().collect();
        Self {
            anchor: anchor.filter(|_| !indices.is_empty()),
            indices,
            anchor_base: std::collections::BTreeSet::new(),
        }
    }

    fn clear(&mut self) {
        self.indices.clear();
        self.anchor = None;
        self.anchor_base.clear();
    }

    /// Collapses the selection onto one commit — a plain click or a plain
    /// `j`/`k`, which must behave exactly as they did before multi-select.
    fn replace(&mut self, commit_index: usize) {
        self.indices.clear();
        self.indices.insert(commit_index);
        self.anchor = Some(commit_index);
        // Extending from here selects exactly the anchor range.
        self.anchor_base.clear();
    }

    /// Adds or removes one commit, leaving the rest of the selection alone, and
    /// re-anchors so a following range extension grows from this commit.
    fn toggle(&mut self, commit_index: usize) {
        if !self.indices.remove(&commit_index) {
            self.indices.insert(commit_index);
        }
        self.anchor = Some(commit_index);
        self.anchor_base = self.indices.clone();
    }

    /// Selects the inclusive range between the anchor and `commit_index`, on top
    /// of whatever was selected when the anchor was set.
    fn extend_to(&mut self, commit_index: usize) {
        let Some(anchor) = self.anchor else {
            self.replace(commit_index);
            return;
        };
        let (first, last) = (anchor.min(commit_index), anchor.max(commit_index));
        self.indices = self.anchor_base.clone();
        self.indices.extend(first..=last);
    }

    fn contains(&self, commit_index: usize) -> bool {
        self.indices.contains(&commit_index)
    }

    fn len(&self) -> usize {
        self.indices.len()
    }

    fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// Members in ascending commit order — newest commit first, since the commit
    /// list itself is ordered newest first.
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.indices.iter().copied()
    }
}

/// The checkout the window shows, as the graph last heard of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Checkout {
    path: PathBuf,
    head: Option<git2::Oid>,
}

/// A row the graph selects on its own once it is there: see
/// [`GraphView::follow_checkout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Follow {
    /// The checkout's pending changes, or HEAD when it has none.
    PendingOrHead,
    Head,
}

/// Where the selection goes when the checkout shown goes from `previous` to
/// `current`, or `None` to leave it. `selected` is the only commit selected,
/// `idle` whether nothing is.
fn follow_step(
    previous: Option<&Checkout>,
    current: &Checkout,
    selected: Option<git2::Oid>,
    idle: bool,
) -> Option<Follow> {
    let Some(previous) = previous else {
        return idle.then_some(Follow::PendingOrHead);
    };
    // Another checkout came to the front; that is not HEAD moving.
    if previous.path != current.path || previous.head == current.head {
        return None;
    }
    let was_on_head = selected.is_some() && selected == previous.head;
    (idle || was_on_head).then_some(Follow::Head)
}

/// The commit graph panel.
pub struct GraphView {
    commits: Arc<Vec<CommitInfo>>,
    graph_rows: Arc<Vec<GraphRow>>,
    /// The text each commit row shows, index for index with `commits`.
    row_text: Arc<Vec<CommitRowText>>,
    /// Lanes the graph column is currently sized for.
    shown_lanes: usize,
    /// Lanes drawn by the rows on screen, measured by the list each time it
    /// lays out. Shared with the list's render callback, which runs after
    /// `render` has returned.
    lanes_on_screen: Rc<Cell<usize>>,
    /// Pending shrink of the graph column, replaced while the rows on screen
    /// keep changing so the column only narrows once scrolling settles.
    shrink_graph_task: Option<gpui::Task<()>>,
    selected_index: Option<usize>,
    selected_oid: Option<git2::Oid>,
    /// Every selected commit. The cursor (`selected_index`) is the member that
    /// drives the diff and detail panels; the rest are highlighted only.
    selection: CommitSelection,
    /// [`Self::selection`] projected onto list indices, so a row can test its own
    /// membership without walking the set on every frame.
    selected_rows: Arc<HashSet<usize>>,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<ContextMenuState>,
    show_search: bool,
    filter_matches: Vec<usize>,
    filter_match_set_arc: Arc<HashSet<usize>>,
    current_match: usize,
    /// The commit `current_match` is on, so a refresh keeps the place in the
    /// matches.
    current_match_oid: Option<git2::Oid>,
    /// The query the matches are for, in lower case.
    search_query: SharedString,
    /// Whether a search that has found nothing yet still selects its first
    /// match when a page of older history brings one.
    jump_when_found: bool,
    search_editor: Entity<rgitui_ui::TextInput>,
    graph_focus: FocusHandle,
    all_commits_loaded: bool,
    /// Commit to scroll to once the commit list is refreshed and it is present.
    /// Set when a commit is revealed before the page holding it has loaded.
    pending_scroll: Option<PendingScroll>,
    /// The checkout the selection follows, once its status is known.
    checkout: Option<Checkout>,
    /// The row to select as soon as it is laid out. Any selection made
    /// meanwhile replaces it.
    follow: Option<Follow>,
    /// Whose commits are listed: everyone's, agents' or humans'. Applied to
    /// whatever list the workspace hands over, so it survives refreshes and
    /// paging.
    author_kind_filter: AuthorKindFilter,
    /// Whether the pointer is over the Display Settings button, whose own
    /// click toggles the popover: a press there is left to the button rather
    /// than closing the popover as a press outside it.
    settings_button_hovered: bool,
    /// Redraws the relative dates once a minute. Started by a render, so it
    /// stops once the graph is no longer drawn.
    date_tick: Option<gpui::Task<()>>,
    /// The commit list and graph style the graph was last laid out for.
    graph_source: Option<GraphSource>,
    /// The background layout of the newest commit list. Replacing it drops,
    /// and so cancels, a layout that a newer list has made pointless.
    layout_task: Option<gpui::Task<()>>,
    search_debounce_task: Option<gpui::Task<()>>,
    /// The search in progress; replacing it cancels a search a newer query or
    /// commit list has made pointless.
    search_task: Option<gpui::Task<()>>,
    worktree_infos: Vec<WorktreeGraphInfo>,
    worktree_row_positions: Vec<WorktreeRowPosition>,
    /// Ascending list indices occupied by worktree pseudo-nodes. Drives the
    /// list-index ↔ commit-index mapping.
    worktree_rows: Vec<usize>,
    virtual_rows_prefix: Arc<Vec<usize>>,
    show_settings_popover: bool,
    /// Whether "My Commits" filter is active — show only commits by the current user.
    my_commits_active: bool,
    /// Whether a page of history is being loaded, shown on the load-more row
    /// (or in place of the empty list) rather than in a toast.
    loading_more: bool,
    /// Whether HEAD is detached, which changes how the HEAD row is marked.
    head_detached: bool,
    /// Whether the checkout in view is being bisected.
    bisecting: bool,
    /// Whether a remote is on GitHub, where a commit can be looked at.
    on_github: bool,
    /// Loaded commits that no remote-tracking branch reaches.
    unpushed_commits: Arc<HashSet<git2::Oid>>,
    /// How many commits were listed when scrolling last asked for more. One
    /// that brings none is not repeated, or a page that cannot be read would be
    /// asked for on every frame.
    loaded_ahead_at: Option<usize>,
    /// Height of a row as last drawn.
    row_height: f32,
    /// The branch HEAD is on while it has no commit yet.
    unborn_branch: Option<String>,
    /// Why the repository could not be read.
    load_error: Option<Message>,
    /// The branch the current worktree has checked out, which the HEAD row's
    /// ref chips mark when several branches point at HEAD's commit.
    head_branch: Option<String>,
    /// The branch each checkout is on, clean ones included.
    checkout_branches: HashMap<PathBuf, Option<String>>,
    /// Cached bounds of the graph container div, used to convert window-relative
    /// click positions to container-relative coordinates for context menu placement.
    container_bounds: Bounds<Pixels>,
    /// OID of the commit currently being dragged (for drag-to-rebase).
    dragging_oid: Option<git2::Oid>,
    /// Cursor position where the drag gesture began.
    drag_start_position: Option<Point<Pixels>>,
    /// Whether the pointer has moved far enough to count as a drag gesture.
    drag_moved: bool,
    /// Whether a drag-to-rebase was just completed (suppresses click-to-select).
    suppress_next_click: bool,
    /// Column widths while a column is being resized, `None` otherwise.
    ///
    /// Held here during the drag and written to settings once when it ends:
    /// every settings change repaints every window, which per mouse move is
    /// the cost of the whole app's render for each pixel dragged.
    resizing_columns: Option<ColumnWidths>,
}

impl EventEmitter<GraphViewEvent> for GraphView {}

impl GraphView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let search_editor = cx.new(|cx| {
            let mut ti = rgitui_ui::TextInput::new(cx);
            ti.set_placeholder_message(key!("graph.search.placeholder"));
            ti.set_compact(true);
            ti
        });

        cx.subscribe(
            &search_editor,
            |this: &mut Self, _, event: &rgitui_ui::TextInputEvent, cx| match event {
                rgitui_ui::TextInputEvent::Changed(_) => {
                    this.schedule_search_filter(cx);
                }
                rgitui_ui::TextInputEvent::Submit => {
                    this.jump_to_next_match(cx);
                }
                rgitui_ui::TextInputEvent::Blurred => {}
            },
        )
        .detach();

        Self {
            commits: Arc::new(Vec::new()),
            graph_rows: Arc::new(Vec::new()),
            row_text: Arc::new(Vec::new()),
            shown_lanes: 1,
            lanes_on_screen: Rc::new(Cell::new(1)),
            shrink_graph_task: None,
            selected_index: None,
            selected_oid: None,
            selection: CommitSelection::default(),
            selected_rows: Arc::new(HashSet::new()),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            show_search: false,
            filter_matches: Vec::new(),
            filter_match_set_arc: Arc::new(HashSet::new()),
            current_match: 0,
            current_match_oid: None,
            search_query: SharedString::default(),
            jump_when_found: false,
            search_editor,
            graph_focus: cx.focus_handle(),
            all_commits_loaded: false,
            pending_scroll: None,
            checkout: None,
            follow: None,
            author_kind_filter: AuthorKindFilter::All,
            settings_button_hovered: false,
            date_tick: None,
            graph_source: None,
            layout_task: None,
            search_debounce_task: None,
            search_task: None,
            worktree_infos: Vec::new(),
            worktree_row_positions: Vec::new(),
            worktree_rows: Vec::new(),
            virtual_rows_prefix: Arc::new(Vec::new()),
            show_settings_popover: false,
            my_commits_active: false,
            loading_more: false,
            head_detached: false,
            bisecting: false,
            on_github: false,
            unpushed_commits: Arc::new(HashSet::new()),
            loaded_ahead_at: None,
            row_height: ROW_HEIGHT,
            unborn_branch: None,
            load_error: None,
            head_branch: None,
            checkout_branches: HashMap::new(),
            container_bounds: Bounds::new(Point::new(px(0.), px(0.)), Size::new(px(0.), px(0.))),
            dragging_oid: None,
            drag_start_position: None,
            drag_moved: false,
            suppress_next_click: false,
            resizing_columns: None,
        }
    }

    /// The column widths to lay out with: the ones being dragged, if a resize
    /// is in progress, otherwise the saved ones.
    fn column_widths(&self, cx: &App) -> ColumnWidths {
        self.resizing_columns
            .unwrap_or_else(|| ColumnWidths::from_settings(cx.global::<SettingsState>().settings()))
    }

    /// Applies one step of a column resize drag.
    fn resize_columns(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut ColumnWidths)) {
        let mut widths = self.column_widths(cx);
        change(&mut widths);
        self.resizing_columns = Some(widths);
        cx.notify();
    }

    /// Ends a column resize drag, saving the widths it arrived at.
    fn finish_column_resize(&mut self, cx: &mut Context<Self>) {
        let Some(widths) = self.resizing_columns.take() else {
            return;
        };
        if widths != ColumnWidths::from_settings(cx.global::<SettingsState>().settings()) {
            cx.update_global::<SettingsState, _>(|state, _| {
                widths.write_to(state.settings_mut());
                if let Err(error) = state.save() {
                    log::warn!("Failed to save column widths: {}", error);
                }
            });
        }
        cx.notify();
    }

    /// Puts one column back to the width it has by default.
    fn reset_column_width(
        &mut self,
        cx: &mut Context<Self>,
        reset: impl FnOnce(&mut ColumnWidths, ColumnWidths),
    ) {
        let defaults = ColumnWidths::from_settings(&AppSettings::default());
        self.resize_columns(cx, |widths| reset(widths, defaults));
        self.finish_column_resize(cx);
    }

    /// Focus the graph view for keyboard navigation.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.graph_focus.focus(window, cx);
        cx.notify();
    }

    /// Check if the graph view is currently focused.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.graph_focus.is_focused(window)
    }

    /// Whether focus is on the graph or anything inside it, such as the search
    /// field. Resolved against the most recently rendered frame.
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.graph_focus.contains_focused(window, cx)
    }

    /// Whether "My Commits" filter is currently active.
    pub fn my_commits_active(&self) -> bool {
        self.my_commits_active
    }

    /// Whose commits the graph lists.
    pub fn author_kind_filter(&self) -> AuthorKindFilter {
        self.author_kind_filter
    }

    /// Lists only agents' or humans' commits, or everyone's, laying the list
    /// out again from the commits last handed over.
    pub fn set_author_kind_filter(&mut self, filter: AuthorKindFilter, cx: &mut Context<Self>) {
        if self.author_kind_filter == filter {
            return;
        }
        self.author_kind_filter = filter;
        if let Some(commits) = self
            .graph_source
            .as_ref()
            .map(|source| source.commits.clone())
        {
            self.set_commits(commits, cx);
        }
        cx.notify();
    }

    pub fn set_commits(&mut self, commits: Arc<Vec<CommitInfo>>, cx: &mut Context<Self>) {
        let settings = cx.global::<SettingsState>().settings();
        let graph_style = settings.graph_style;
        let filter = self.author_kind_filter;
        // The same list handed over again, which most refreshes do, is settled
        // without looking at its contents.
        if self.graph_source.as_ref().is_some_and(|source| {
            source.is_same_list(&commits, graph_style, filter, &settings.agent_patterns)
        }) {
            return;
        }
        let agent_patterns = match self.graph_source.as_ref() {
            Some(source) if source.agent_patterns.as_slice() == settings.agent_patterns => {
                source.agent_patterns.clone()
            }
            _ => Arc::new(settings.agent_patterns.clone()),
        };
        // A new list with the same commits and refs lays out the same.
        let new_hash = Self::compute_commits_hash(&commits, &graph_style);
        let unchanged = self.graph_source.as_ref().is_some_and(|source| {
            source.hash == new_hash && source.same_filter(filter, &agent_patterns)
        });
        self.graph_source = Some(GraphSource {
            commits: commits.clone(),
            graph_style,
            author_kind_filter: filter,
            agent_patterns: agent_patterns.clone(),
            hash: new_hash,
        });
        if unchanged {
            log::debug!(
                "GraphView::set_commits: hash unchanged ({:#x}), skipping ({} commits)",
                new_hash,
                commits.len()
            );
            return;
        }
        log::debug!(
            "GraphView::set_commits: hash changed -> {:#x}, spawning graph compute for {} commits",
            new_hash,
            commits.len()
        );

        // Lay out on the background executor. Replacing the previous task
        // cancels a layout of a list this one supersedes.
        self.layout_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let (commits_for_apply, graph_rows, row_text) = cx
                .background_executor()
                .spawn(async move {
                    let (shown, row_text) =
                        filter_by_author_kind(&commits, filter, &agent_patterns);
                    let graph_rows = compute_graph(&shown);
                    (shown, graph_rows, row_text)
                })
                .await;

            this.update(cx, |this: &mut GraphView, cx| {
                this.layout_task = None;
                let top_row = this.top_row();
                let prev_matches: HashSet<git2::Oid> = this
                    .filter_matches
                    .iter()
                    .filter_map(|commit_index| this.commits.get(*commit_index))
                    .map(|commit| commit.oid)
                    .collect();
                // Capture selection against the currently displayed snapshot. Commits and
                // rows must be swapped together: pairing new commits with old rows can index
                // the wrong commit while a background graph computation is in flight.
                let prev_worktree = this.selected_worktree();
                // The multi-selection is remembered by OID too: commit indices
                // shift whenever commits are loaded, filtered or reordered.
                let prev_selected_oids: Vec<git2::Oid> = this
                    .selection
                    .iter()
                    .filter_map(|commit_index| this.commits.get(commit_index))
                    .map(|commit| commit.oid)
                    .collect();
                let prev_anchor_oid = this
                    .selection
                    .anchor()
                    .and_then(|commit_index| this.commits.get(commit_index))
                    .map(|commit| commit.oid);

                this.commits = commits_for_apply;
                this.graph_rows = Arc::new(graph_rows);
                this.row_text = Arc::new(row_text);
                log::debug!(
                    "GraphView: graph rows applied: {} rows",
                    this.graph_rows.len()
                );
                this.recompute_worktree_positions();

                this.restore_cursor(prev_worktree);

                // Members that survived the reload keep their place in the
                // selection; the rest are dropped along with their commits.
                let restored: Vec<usize> = prev_selected_oids
                    .iter()
                    .filter_map(|oid| this.commits.iter().position(|commit| commit.oid == *oid))
                    .collect();
                let restored_anchor = prev_anchor_oid
                    .and_then(|oid| this.commits.iter().position(|commit| commit.oid == oid));
                this.selection = CommitSelection::from_parts(restored, restored_anchor);
                this.sync_selected_rows();

                // The matches index into the list just replaced. They are moved
                // to where their commits are now, and the search is run again
                // for what the new list adds.
                if this.show_search && !this.search_editor.read(cx).is_empty() {
                    let matches = this
                        .commits
                        .iter()
                        .enumerate()
                        .filter(|(_, commit)| prev_matches.contains(&commit.oid))
                        .map(|(index, _)| index)
                        .collect();
                    this.set_matches(matches);
                    this.update_search_filter(cx);
                }
                // The menu closes with the commit it is for.
                if let Some(menu) = &this.context_menu {
                    if !this.commits.iter().any(|commit| commit.oid == menu.oid) {
                        this.context_menu = None;
                    }
                }
                this.keep_top_row(top_row);

                this.settle_pending_scroll(cx);
                this.apply_follow(cx);

                cx.notify();
            })
            .ok();
        }));
    }

    /// Records whether a page of history is loading, so the load-more row can
    /// say so where the user clicked instead of a toast saying it elsewhere.
    pub fn set_loading_more(&mut self, loading: bool, cx: &mut Context<Self>) {
        if self.loading_more != loading {
            self.loading_more = loading;
            cx.notify();
        }
    }

    /// Mark that all available commits have been loaded (disables "load more").
    pub fn set_all_loaded(&mut self, loaded: bool, cx: &mut Context<Self>) {
        self.all_commits_loaded = loaded;
        // A last page that brought nothing new lays nothing out, so a reveal
        // waiting for it is settled here.
        if loaded && self.layout_task.is_none() {
            self.settle_pending_scroll(cx);
        }
        cx.notify();
    }

    /// Goes to the commit a reveal is waiting for, if it has arrived. A found
    /// target stops waiting: left pending, every later refresh would pull the
    /// selection back to it.
    fn settle_pending_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_scroll else {
            return;
        };
        match pending_scroll_step(pending, &self.commits, self.all_commits_loaded) {
            PendingScrollStep::Reveal(index) => {
                self.pending_scroll = None;
                self.reveal_loaded_commit(pending, index, cx);
            }
            PendingScrollStep::Abandon => {
                self.pending_scroll = None;
                cx.emit(GraphViewEvent::RevealFailed(pending.oid));
                cx.notify();
            }
            PendingScrollStep::LoadMore => cx.emit(GraphViewEvent::LoadMoreCommits),
        }
    }

    /// Stop paging for the commit being revealed, because the user said so.
    fn cancel_reveal(&mut self, cx: &mut Context<Self>) {
        self.pending_scroll = None;
        cx.notify();
    }

    /// Stop paging for the commit at `oid`, which no ref leads to.
    pub fn abandon_reveal(&mut self, oid: git2::Oid, cx: &mut Context<Self>) {
        if self
            .pending_scroll
            .is_some_and(|pending| pending.oid == oid)
        {
            self.pending_scroll = None;
            cx.emit(GraphViewEvent::RevealFailed(oid));
            cx.notify();
        }
    }

    /// Ask for another page for the commit being revealed when the last one
    /// brought nothing to look through: a refresh replaced the list it would have
    /// continued.
    pub fn continue_reveal(&mut self, cx: &mut Context<Self>) {
        if self.pending_scroll.is_some() && self.layout_task.is_none() {
            cx.emit(GraphViewEvent::LoadMoreCommits);
        }
    }

    /// Stop waiting for older history: a page of it could not be read.
    pub fn history_unavailable(&mut self, cx: &mut Context<Self>) {
        self.pending_scroll = None;
        self.jump_when_found = false;
        cx.notify();
    }

    /// The row at the top of the list and where it is, or `None` while the list
    /// is at its start: there the newest rows are what the user is looking at.
    fn top_row(&self) -> Option<(usize, TopRow)> {
        let offset = f32::from(self.scroll_handle.0.borrow().base_handle.offset().y);
        let index = (-offset / self.row_height) as usize;
        if index == 0 {
            return None;
        }
        let row = match self.worktree_row_at_list_index(index) {
            Some(position) => {
                let info = self.worktree_infos.get(position.worktree_idx)?;
                TopRow::Worktree(info.worktree_path.clone())
            }
            None => {
                let commit_index = self.commit_index_for_list_index(index)?;
                TopRow::Commit(self.commits.get(commit_index)?.oid)
            }
        };
        Some((index, row))
    }

    /// Scrolls by as many rows as appeared or disappeared above `top_row`, so
    /// that a commit, a fetch or a worktree turning dirty does not move what the
    /// user is reading.
    fn keep_top_row(&mut self, top_row: Option<(usize, TopRow)>) {
        let Some((before, row)) = top_row else {
            return;
        };
        let now = match row {
            TopRow::Commit(oid) => self
                .commits
                .iter()
                .position(|commit| commit.oid == oid)
                .and_then(|index| self.list_index_for_commit_index(index)),
            TopRow::Worktree(path) => self.list_index_for_worktree(&path),
        };
        let Some(now) = now.filter(|now| *now != before) else {
            return;
        };
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        offset.y -= px((now as f32 - before as f32) * self.row_height);
        handle.set_offset(offset);
    }

    /// Record whether one of the repository's remotes is on GitHub.
    pub fn set_on_github(&mut self, on_github: bool, cx: &mut Context<Self>) {
        if self.on_github != on_github {
            self.on_github = on_github;
            cx.notify();
        }
    }

    /// Record the loaded commits that no remote-tracking branch reaches.
    pub fn set_unpushed_commits(
        &mut self,
        unpushed_commits: Arc<HashSet<git2::Oid>>,
        cx: &mut Context<Self>,
    ) {
        if !Arc::ptr_eq(&self.unpushed_commits, &unpushed_commits) {
            self.unpushed_commits = unpushed_commits;
            cx.notify();
        }
    }

    /// Record whether HEAD is detached. Checking out a commit a branch already
    /// points at leaves the commits and their refs unchanged, so this is the
    /// only thing that tells the HEAD row to change its marking.
    pub fn set_head_detached(&mut self, detached: bool, cx: &mut Context<Self>) {
        if self.head_detached != detached {
            self.head_detached = detached;
            cx.notify();
        }
    }

    /// Record whether the checkout in view is being bisected.
    pub fn set_bisecting(&mut self, bisecting: bool, cx: &mut Context<Self>) {
        if self.bisecting != bisecting {
            self.bisecting = bisecting;
            cx.notify();
        }
    }

    /// Record the branch HEAD is on while it has no commit yet.
    pub fn set_unborn_branch(&mut self, branch: Option<String>, cx: &mut Context<Self>) {
        if self.unborn_branch != branch {
            self.unborn_branch = branch;
            cx.notify();
        }
    }

    /// Record why the repository could not be read, to be shown in place of the
    /// commits while there are none.
    pub fn set_load_error(&mut self, error: Option<Message>, cx: &mut Context<Self>) {
        self.load_error = error;
        cx.notify();
    }

    /// Select HEAD's commit and scroll it into view, loading history until it
    /// arrives.
    ///
    /// HEAD can sit beyond the loaded pages, a detached checkout of an old tag
    /// for one. The history walk always includes HEAD, so paging reaches it —
    /// unless "My Commits" leaves out another author's commit. When HEAD is not
    /// already loaded the filter is lifted, since it may be what hides HEAD.
    pub fn reveal_head(&mut self, head: git2::Oid, cx: &mut Context<Self>) {
        self.reveal_through_history(
            PendingScroll {
                oid: head,
                show_worktree_rows: false,
            },
            cx,
        );
    }

    /// Selects the commit at `oid`, an ancestor of one that is loaded, and
    /// scrolls to it, loading history until it arrives.
    pub fn reveal_ancestor(&mut self, oid: git2::Oid, cx: &mut Context<Self>) {
        self.reveal_head(oid, cx);
    }

    /// Select the commit a worktree is on and scroll to it with the worktree's
    /// pending-changes row above it, loading history until the commit arrives.
    fn reveal_worktree_head(&mut self, head: git2::Oid, cx: &mut Context<Self>) {
        self.reveal_through_history(
            PendingScroll {
                oid: head,
                show_worktree_rows: true,
            },
            cx,
        );
    }

    /// Reveals a commit, paging until it arrives and lifting whichever author
    /// filter may be hiding it.
    fn reveal_through_history(&mut self, target: PendingScroll, cx: &mut Context<Self>) {
        let head = target.oid;
        let head_loaded = self.commits.iter().any(|commit| commit.oid == head);
        if head_loaded {
            self.reveal_commit(target, cx);
            return;
        }
        cx.emit(GraphViewEvent::RevealingUnloaded(head));
        // The author kind filter may be what hides HEAD: lift it, and reveal
        // HEAD once the unfiltered list is laid out.
        if self.author_kind_filter != AuthorKindFilter::All {
            self.pending_scroll = Some(target);
            self.set_author_kind_filter(AuthorKindFilter::All, cx);
            if !self.my_commits_active {
                return;
            }
        }
        if !self.my_commits_active {
            self.reveal_commit(target, cx);
            return;
        }
        self.my_commits_active = false;
        self.all_commits_loaded = false;
        // The unfiltered first page can equal the filtered list when every
        // commit on it is the user's, and an unchanged list is never applied —
        // which is where the pending scroll is picked up.
        self.graph_source = None;
        self.pending_scroll = Some(target);
        // Its handler reloads history without the author filter.
        cx.emit(GraphViewEvent::ToggleMyCommits);
        cx.notify();
    }

    /// Update the worktree node data shown in the graph.
    pub fn set_worktree_statuses(&mut self, infos: Vec<WorktreeGraphInfo>, cx: &mut Context<Self>) {
        // Read before the clean worktrees are dropped: the current one is
        // usually clean, and its branch is still the one HEAD is on.
        self.head_branch = infos
            .iter()
            .find(|info| info.is_current)
            .and_then(|info| info.branch.clone());
        self.checkout_branches = infos
            .iter()
            .map(|info| (info.worktree_path.clone(), info.branch.clone()))
            .collect();
        let top_row = self.top_row();
        let filtered: Vec<WorktreeGraphInfo> = infos
            .into_iter()
            .filter(|info| info.staged_count > 0 || info.unstaged_count > 0)
            .collect();
        let selected_worktree = self.selected_worktree();
        self.worktree_infos = filtered;
        self.recompute_worktree_positions();
        self.restore_cursor(selected_worktree);
        self.keep_top_row(top_row);
        cx.notify();
    }

    /// Tells the graph which checkout the window shows and the commit it is
    /// on, after its commits and worktree rows were updated.
    ///
    /// The first time, with nothing selected yet, this selects the checkout's
    /// pending changes, or HEAD when there are none. From then on, a selection
    /// that was on HEAD stays on it when a commit, an amend or a checkout moves
    /// it; one the user put anywhere else is left alone.
    pub fn follow_checkout(
        &mut self,
        path: &Path,
        head: Option<git2::Oid>,
        cx: &mut Context<Self>,
    ) {
        let current = Checkout {
            path: path.to_path_buf(),
            head,
        };
        let idle = self.selected_index.is_none() && self.pending_scroll.is_none();
        let selected = self.selected_oid.filter(|_| self.selection.len() <= 1);
        if let Some(follow) = follow_step(self.checkout.as_ref(), &current, selected, idle) {
            self.follow = Some(follow);
        }
        self.checkout = Some(current);
        self.apply_follow(cx);
    }

    /// Tells the graph that the window turned to another checkout. Nothing is
    /// selected for it, except that with nothing selected at all, `select`
    /// goes to its pending changes, or to HEAD.
    pub fn show_checkout(
        &mut self,
        path: &Path,
        head: Option<git2::Oid>,
        select: bool,
        cx: &mut Context<Self>,
    ) {
        self.checkout = Some(Checkout {
            path: path.to_path_buf(),
            head,
        });
        if select && self.selected_index.is_none() && self.pending_scroll.is_none() {
            self.follow = Some(Follow::PendingOrHead);
        }
        self.apply_follow(cx);
        cx.notify();
    }

    /// Selects the row [`Self::follow`] waits for, if it has been laid out.
    fn apply_follow(&mut self, cx: &mut Context<Self>) {
        let (Some(follow), Some(checkout)) = (self.follow, self.checkout.as_ref()) else {
            return;
        };
        // The commit asked for is still being loaded.
        if self.pending_scroll.is_some() {
            return;
        }
        let pending_row = match follow {
            Follow::PendingOrHead => self.list_index_for_worktree(&checkout.path),
            Follow::Head => None,
        };
        let row = pending_row.or_else(|| {
            let head = checkout.head?;
            let commit_index = self.commits.iter().position(|commit| commit.oid == head)?;
            self.list_index_for_commit_index(commit_index)
        });
        if let Some(row) = row {
            self.select_list_index(row, cx);
        }
    }

    /// Moves the cursor onto the pending-changes row of the worktree at `path`
    /// because one of its files is being shown. The file is what was asked
    /// for, so this does not announce the row as selected.
    pub fn mark_worktree_selected(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(row) = self.list_index_for_worktree(path) else {
            return;
        };
        self.selection_moved_by_user();
        if self.selected_index == Some(row) {
            return;
        }
        self.selected_index = Some(row);
        self.selected_oid = None;
        self.selection.clear();
        self.sync_selected_rows();
        cx.emit(GraphViewEvent::SelectionChanged);
        cx.notify();
    }

    fn list_index_for_worktree(&self, path: &Path) -> Option<usize> {
        self.worktree_row_positions
            .iter()
            .find(|position| {
                self.worktree_infos
                    .get(position.worktree_idx)
                    .is_some_and(|info| info.worktree_path == path)
            })
            .map(|position| position.list_index)
    }

    /// The worktree whose row the cursor is on.
    fn selected_worktree(&self) -> Option<PathBuf> {
        let position = self.worktree_row_at_list_index(self.selected_index?)?;
        let info = self.worktree_infos.get(position.worktree_idx)?;
        Some(info.worktree_path.clone())
    }

    /// Puts the cursor back on the commit, or the pending changes of
    /// `worktree`, it was on before the rows changed. Rows appear and
    /// disappear above it, so its index does not say which row that was.
    fn restore_cursor(&mut self, worktree: Option<PathBuf>) {
        self.selected_index = match (self.selected_oid, &worktree) {
            (Some(oid), _) => self
                .commits
                .iter()
                .position(|commit| commit.oid == oid)
                .and_then(|index| self.list_index_for_commit_index(index)),
            (None, Some(path)) => self.list_index_for_worktree(path),
            (None, None) => None,
        };
        if self.selected_index.is_some() {
            return;
        }
        self.selected_oid = None;
        // Its changes were committed or discarded: what is left to show of the
        // checkout is the commit it is on.
        if worktree.is_some() && worktree.as_ref() == self.checkout.as_ref().map(|c| &c.path) {
            self.follow = Some(Follow::Head);
        }
    }

    /// Resize the graph column for the lanes the rows on screen draw.
    ///
    /// Wider takes effect at once so no lane is ever hidden behind a column
    /// that is still catching up. Narrower waits [`GRAPH_SHRINK_DELAY`] after
    /// the rows on screen last changed, then fits whatever is on screen then.
    fn fit_graph_to_lanes(&mut self, lanes: usize, cx: &mut Context<Self>) {
        match lanes.cmp(&self.shown_lanes) {
            std::cmp::Ordering::Greater => {
                self.shown_lanes = lanes;
                self.shrink_graph_task = None;
                cx.notify();
            }
            std::cmp::Ordering::Equal => {
                self.shrink_graph_task = None;
            }
            std::cmp::Ordering::Less => {
                self.shrink_graph_task =
                    Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                        smol::Timer::after(GRAPH_SHRINK_DELAY).await;
                        this.update(cx, |this, cx| {
                            this.shrink_graph_task = None;
                            let on_screen = this.lanes_on_screen.get();
                            if on_screen < this.shown_lanes {
                                this.shown_lanes = on_screen;
                                cx.notify();
                            }
                        })
                        .ok();
                    }));
            }
        }
    }

    fn recompute_worktree_positions(&mut self) {
        self.worktree_row_positions =
            compute_worktree_row_positions(&self.commits, &self.graph_rows, &self.worktree_infos);
        // `compute_worktree_row_positions` returns positions sorted by list index,
        // which is what the mapping helpers rely on.
        self.worktree_rows = self
            .worktree_row_positions
            .iter()
            .map(|position| position.list_index)
            .collect();
        debug_assert!(self.worktree_rows.windows(2).all(|pair| pair[0] < pair[1]));

        let visible_commit_count = self.commits.len().min(self.graph_rows.len());
        let total_items = visible_commit_count + self.worktree_row_positions.len();
        let mut virtual_rows_prefix = vec![0; total_items];
        let mut virtual_count = 0;
        for (list_index, prefix) in virtual_rows_prefix.iter_mut().enumerate() {
            if self.worktree_rows.binary_search(&list_index).is_ok() {
                virtual_count += 1;
            }
            *prefix = virtual_count;
        }
        self.virtual_rows_prefix = Arc::new(virtual_rows_prefix);
        // Rows shift when a worktree row appears or disappears, so the projection
        // of the selection onto list indices has to follow.
        self.sync_selected_rows();
    }

    fn worktree_row_at_list_index(&self, list_index: usize) -> Option<&WorktreeRowPosition> {
        self.worktree_row_positions
            .iter()
            .find(|position| position.list_index == list_index)
    }

    fn commit_index_for_list_index(&self, list_index: usize) -> Option<usize> {
        if list_index >= self.total_list_items() {
            return None;
        }
        commit_index_for_row(&self.worktree_rows, list_index)
    }

    fn list_index_for_commit_index(&self, commit_index: usize) -> Option<usize> {
        row_for_commit_index(
            &self.worktree_rows,
            self.commits.len().min(self.graph_rows.len()),
            commit_index,
        )
    }

    /// Re-projects [`Self::selection`] onto the list indices the rows are drawn at.
    fn sync_selected_rows(&mut self) {
        let rows: HashSet<usize> = self
            .selection
            .iter()
            .filter_map(|commit_index| self.list_index_for_commit_index(commit_index))
            .collect();
        self.selected_rows = Arc::new(rows);
    }

    /// Total number of list items (virtual worktree rows + commits).
    /// Uses the minimum of commits and graph_rows to avoid index-out-of-bounds
    /// while graph computation is still running on the background thread.
    fn total_list_items(&self) -> usize {
        self.commits.len().min(self.graph_rows.len()) + self.worktree_row_positions.len()
    }

    pub fn selected_commit(&self) -> Option<&CommitInfo> {
        self.selected_index.and_then(|i| {
            self.commit_index_for_list_index(i)
                .and_then(|commit_index| self.commits.get(commit_index))
        })
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected_index
    }

    /// Every selected commit, newest first.
    ///
    /// One plain click or one `j` leaves exactly one entry here, so callers that
    /// only care about the cursor can keep using [`Self::selected_commit`].
    pub fn selected_commits(&self) -> Vec<&CommitInfo> {
        self.selection
            .iter()
            .filter_map(|commit_index| self.commits.get(commit_index))
            .collect()
    }

    /// The OIDs of [`Self::selected_commits`], newest first.
    pub fn selected_commit_oids(&self) -> Vec<git2::Oid> {
        self.selected_commits()
            .into_iter()
            .map(|commit| commit.oid)
            .collect()
    }

    /// How many commits are selected. Zero while a worktree row is the cursor.
    pub fn selected_commit_count(&self) -> usize {
        self.selection.len()
    }

    pub fn commit_count(&self) -> usize {
        self.commits.len()
    }

    /// Total number of rows in the list (includes the virtual working tree row).
    pub fn row_count(&self) -> usize {
        self.total_list_items()
    }

    /// What decides the entries of the context menu opened on `commit`.
    fn menu_groups(&self, commit: &CommitInfo) -> Vec<Vec<menu::GraphMenuItem>> {
        let checkout = self.checkout.as_ref();
        let is_head = checkout.is_some_and(|checkout| checkout.head == Some(commit.oid));
        let current_branch = match checkout {
            Some(checkout) => self
                .checkout_branches
                .get(&checkout.path)
                .and_then(|branch| branch.as_deref()),
            None => self.head_branch.as_deref(),
        };
        let refs = ordered_row_refs(
            &commit.refs,
            self.head_branch.as_deref(),
            self.head_detached,
        );
        MenuContext {
            refs: &refs,
            current_branch,
            is_head,
            selected_commits: self.selected_commit_count(),
            bisecting: self.bisecting,
            on_github: self.on_github,
            unpushed: self.unpushed_commits.contains(&commit.oid),
        }
        .groups()
    }

    fn dismiss_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.is_some() {
            self.context_menu = None;
            cx.notify();
        }
    }

    fn show_context_menu(
        &mut self,
        oid: git2::Oid,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = Some(ContextMenuState { oid, position });
        cx.notify();
    }

    // ── Drag-to-rebase ────────────────────────────────────────────────

    /// Begin dragging a commit (called on mousedown of the grip handle).
    fn start_drag(&mut self, oid: git2::Oid, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.dragging_oid = Some(oid);
        self.drag_start_position = Some(position);
        self.drag_moved = false;
        self.suppress_next_click = false;
        cx.notify();
    }

    /// Track whether the pointer has crossed the drag threshold. A plain click on
    /// the grip must not open the interactive rebase dialog.
    fn update_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(start) = self.drag_start_position else {
            return;
        };
        if !self.drag_moved && drag_threshold_exceeded(start, position) {
            self.drag_moved = true;
            self.suppress_next_click = true;
            cx.notify();
        }
    }

    /// Complete a genuine drag and emit InteractiveRebase for the dragged commit.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        let oid = self.dragging_oid.take();
        let should_rebase = self.drag_moved;
        self.drag_start_position = None;
        self.drag_moved = false;
        if should_rebase {
            if let Some(oid) = oid {
                cx.emit(GraphViewEvent::InteractiveRebase(oid));
            }
        } else {
            self.suppress_next_click = false;
        }
        cx.notify();
    }

    /// Select the commit with the given OID and scroll to it, loading history
    /// until it arrives.
    pub fn scroll_to_commit(&mut self, oid: git2::Oid, cx: &mut Context<Self>) {
        self.reveal_through_history(
            PendingScroll {
                oid,
                show_worktree_rows: false,
            },
            cx,
        );
    }

    /// Selects the loaded commit `target` asked for and scrolls it to the top.
    fn reveal_loaded_commit(
        &mut self,
        target: PendingScroll,
        commit_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(list_index) = self.list_index_for_commit_index(commit_index) else {
            return;
        };
        self.select_list_index(list_index, cx);
        let top = if target.show_worktree_rows {
            first_row_hanging_from(&self.worktree_row_positions, commit_index, list_index)
        } else {
            list_index
        };
        self.scroll_handle.scroll_to_item(top, ScrollStrategy::Top);
    }

    /// Reveals `target`, replacing any earlier reveal still waiting for its page:
    /// left in place, it would page on and then pull the selection away.
    fn reveal_commit(&mut self, target: PendingScroll, cx: &mut Context<Self>) {
        self.pending_scroll = None;
        match pending_scroll_step(target, &self.commits, self.all_commits_loaded) {
            PendingScrollStep::Reveal(index) => self.reveal_loaded_commit(target, index, cx),
            PendingScrollStep::Abandon => cx.emit(GraphViewEvent::RevealFailed(target.oid)),
            PendingScrollStep::LoadMore => {
                // Not loaded yet: wait for it and load the next page.
                self.pending_scroll = Some(target);
                cx.emit(GraphViewEvent::LoadMoreCommits);
                cx.notify();
            }
        }
    }

    /// Forgets what the graph was going to select on its own once it loads: the
    /// user has gone somewhere else since.
    fn selection_moved_by_user(&mut self) {
        self.follow = None;
        self.pending_scroll = None;
        self.jump_when_found = false;
    }

    /// Select an item by its index in the uniform list.
    /// This is the public API used by external callers (workspace vim-key navigation).
    pub fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select_list_index(index, cx);
    }

    /// Drop the cursor when it sits on another worktree's pseudo-row.
    ///
    /// Called when the user leaves worktree inspection: the row that put them
    /// there no longer matches what the rest of the window is showing, so
    /// leaving it highlighted misreports the state. The current worktree's own
    /// row is exactly what the window shows after leaving, and selecting that
    /// row is itself how inspection ends — clearing it would undo the click or
    /// keystroke that chose it, and leave `j` stuck on the first row forever.
    pub fn clear_worktree_selection(&mut self, cx: &mut Context<Self>) {
        let on_other_worktree = self
            .selected_index
            .and_then(|index| self.worktree_row_at_list_index(index))
            .and_then(|position| self.worktree_infos.get(position.worktree_idx))
            .is_some_and(|info| !info.is_current);
        if !on_other_worktree {
            return;
        }
        self.selected_index = None;
        self.selected_oid = None;
        self.selection.clear();
        self.sync_selected_rows();
        cx.emit(GraphViewEvent::SelectionChanged);
        cx.notify();
    }

    /// Select an item by its index in the uniform list (accounts for working tree row).
    ///
    /// This is the plain-click / plain-`j` path, so it collapses any multi-selection
    /// back onto the one row and re-anchors range extension there.
    fn select_list_index(&mut self, list_index: usize, cx: &mut Context<Self>) {
        let total = self.total_list_items();
        if list_index >= total {
            return;
        }
        self.selection_moved_by_user();
        self.selected_index = Some(list_index);
        match self.commit_index_for_list_index(list_index) {
            Some(commit_index) => self.selection.replace(commit_index),
            // A worktree row is not a commit, so nothing stays selected.
            None => self.selection.clear(),
        }
        self.sync_selected_rows();
        cx.emit(GraphViewEvent::SelectionChanged);
        if let Some(worktree_idx) = self
            .worktree_row_at_list_index(list_index)
            .map(|position| position.worktree_idx)
        {
            self.selected_oid = None;
            if let Some(worktree_info) = self.worktree_infos.get(worktree_idx) {
                cx.emit(GraphViewEvent::WorktreeNodeSelected {
                    worktree_path: worktree_info.worktree_path.clone(),
                    name: worktree_info.name.clone(),
                });
            }
        } else if let Some(commit_index) = self.commit_index_for_list_index(list_index) {
            if let Some(commit) = self.commits.get(commit_index) {
                self.selected_oid = Some(commit.oid);
                cx.emit(GraphViewEvent::CommitSelected(commit.oid));
            }
        }
        cx.notify();
    }

    /// The commit the cursor sits on, or `None` when it sits on a worktree row.
    fn cursor_commit_index(&self) -> Option<usize> {
        self.selected_index
            .and_then(|list_index| self.commit_index_for_list_index(list_index))
    }

    /// Adds or removes one row without disturbing the rest of the selection —
    /// the secondary-click gesture.
    ///
    /// Worktree rows carry no commit, so a toggle on one is ignored rather than
    /// letting a virtual row into the selection.
    pub fn toggle_selection_at_list_index(&mut self, list_index: usize, cx: &mut Context<Self>) {
        let Some(commit_index) = self.commit_index_for_list_index(list_index) else {
            return;
        };
        if commit_index >= self.commits.len() {
            return;
        }
        self.selection_moved_by_user();
        self.selection.toggle(commit_index);
        if self.selection.contains(commit_index) {
            // Move the cursor onto the row that was just added, so a following
            // extension grows from where the user last clicked.
            self.selected_index = Some(list_index);
            self.selected_oid = self.commits.get(commit_index).map(|commit| commit.oid);
        }
        self.sync_selected_rows();
        self.emit_single_selection(cx);
        cx.emit(GraphViewEvent::SelectionChanged);
        cx.notify();
    }

    /// Extends the selection from the anchor to `list_index` — the shift-click
    /// gesture. A worktree row has no commit to extend to, so it is ignored.
    pub fn extend_selection_to_list_index(&mut self, list_index: usize, cx: &mut Context<Self>) {
        let Some(commit_index) = self.commit_index_for_list_index(list_index) else {
            return;
        };
        self.extend_selection_to_commit(commit_index, None, cx);
    }

    /// Extends the selection down one commit, keeping the anchor put.
    pub fn extend_selection_next(&mut self, cx: &mut Context<Self>) {
        self.extend_selection_by_one(true, cx);
    }

    /// Extends the selection up one commit, keeping the anchor put.
    pub fn extend_selection_prev(&mut self, cx: &mut Context<Self>) {
        self.extend_selection_by_one(false, cx);
    }

    /// Moves the cursor one commit and extends the selection to it.
    ///
    /// The step is taken in *commit* space, so a virtual worktree row between two
    /// commits is stepped straight over: it can never be part of the selection.
    fn extend_selection_by_one(&mut self, forward: bool, cx: &mut Context<Self>) {
        let commit_count = self.commits.len().min(self.graph_rows.len());
        if commit_count == 0 {
            return;
        }
        let Some(cursor) = self.cursor_commit_index() else {
            // The cursor is on a worktree row (or nowhere): there is no commit to
            // extend from, so fall back to plain movement.
            if forward {
                self.select_next_row(cx);
            } else {
                self.select_prev_row(cx);
            }
            return;
        };
        let target = if forward {
            cursor + 1
        } else {
            match cursor.checked_sub(1) {
                Some(target) => target,
                None => return,
            }
        };
        if target >= commit_count {
            return;
        }
        self.extend_selection_to_commit(target, Some(ScrollStrategy::Nearest), cx);
    }

    fn extend_selection_to_commit(
        &mut self,
        commit_index: usize,
        scroll: Option<ScrollStrategy>,
        cx: &mut Context<Self>,
    ) {
        let Some(list_index) = self.list_index_for_commit_index(commit_index) else {
            return;
        };
        if self.selection.anchor().is_none() {
            // Nothing anchored yet: anchor where the cursor is, so shift-j from a
            // fresh selection grows from the current row rather than jumping.
            let anchor = self.cursor_commit_index().unwrap_or(commit_index);
            self.selection.replace(anchor);
        }
        self.selection_moved_by_user();
        self.selection.extend_to(commit_index);
        self.selected_index = Some(list_index);
        self.selected_oid = self.commits.get(commit_index).map(|commit| commit.oid);
        self.sync_selected_rows();
        self.emit_single_selection(cx);
        cx.emit(GraphViewEvent::SelectionChanged);
        if let Some(strategy) = scroll {
            self.scroll_handle.scroll_to_item(list_index, strategy);
        }
        cx.notify();
    }

    /// Emits `CommitSelected` only while exactly one commit is selected.
    ///
    /// Growing a multi-selection must not fire a diff computation per row, so the
    /// diff and detail panels keep showing whatever single commit was last chosen.
    fn emit_single_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.len() != 1 {
            return;
        }
        let Some(commit_index) = self.selection.iter().next() else {
            return;
        };
        let Some(oid) = self.commits.get(commit_index).map(|commit| commit.oid) else {
            return;
        };
        if let Some(list_index) = self.list_index_for_commit_index(commit_index) {
            self.selected_index = Some(list_index);
        }
        self.selected_oid = Some(oid);
        cx.emit(GraphViewEvent::CommitSelected(oid));
    }

    /// Hides the search field and forgets the search.
    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.show_search = false;
        self.search_editor
            .update(cx, |editor: &mut rgitui_ui::TextInput, cx| editor.clear(cx));
        self.search_task = None;
        self.jump_when_found = false;
        self.search_query = SharedString::default();
        self.set_matches(Vec::new());
        cx.notify();
    }

    /// Toggle the search bar visibility. Clears query when hiding.
    pub fn toggle_search(&mut self, cx: &mut Context<Self>) {
        if self.show_search {
            self.close_search(cx);
        } else {
            self.show_search = true;
            cx.notify();
        }
    }

    /// Show the search field and focus it, leaving an open search as it is.
    pub fn open_search_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_search = true;
        self.search_editor
            .update(cx, |e: &mut rgitui_ui::TextInput, cx| e.focus(window, cx));
        cx.notify();
    }

    /// Toggle search with window access (focuses the search input).
    pub fn toggle_search_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.show_search {
            self.open_search_focused(window, cx);
            return;
        }
        self.close_search(cx);
    }

    /// Returns whether the search bar is currently visible.
    pub fn is_search_visible(&self) -> bool {
        self.show_search
    }

    /// Compute a simple hash of the commit list for change detection.
    fn compute_commits_hash(
        commits: &[CommitInfo],
        graph_style: &rgitui_settings::GraphStyle,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        commits.len().hash(&mut hasher);
        for c in commits {
            c.oid.as_bytes().hash(&mut hasher);
            c.refs.len().hash(&mut hasher);
            for r in &c.refs {
                r.display_name().hash(&mut hasher);
            }
        }
        graph_style.hash(&mut hasher);
        hasher.finish()
    }

    /// Re-runs the search once typing pauses, then selects the first match.
    fn schedule_search_filter(&mut self, cx: &mut Context<Self>) {
        self.search_debounce_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            smol::Timer::after(std::time::Duration::from_millis(150)).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.run_search(true, cx);
                });
            });
        }));
    }

    /// Re-runs the search against the current commits, if there is a query.
    fn update_search_filter(&mut self, cx: &mut Context<Self>) {
        self.run_search(false, cx);
    }

    /// Searches the loaded commits for the query on the background executor,
    /// since a long history makes the scan too slow for the UI thread.
    fn run_search(&mut self, jump_to_first: bool, cx: &mut Context<Self>) {
        if self.search_editor.read(cx).is_empty() {
            self.search_task = None;
            self.jump_when_found = false;
            self.search_query = SharedString::default();
            self.set_matches(Vec::new());
            cx.notify();
            return;
        }

        let query = self.search_editor.read(cx).text().to_lowercase();
        let commits = Arc::clone(&self.commits);
        self.search_task = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let searched = Arc::clone(&commits);
            let needle = query.clone();
            let matches = cx
                .background_executor()
                .spawn(async move { search_commits(&searched, &needle) })
                .await;
            this.update(cx, |this: &mut GraphView, cx| {
                // Matches index into the list they were found in.
                if Arc::ptr_eq(&this.commits, &commits) {
                    this.apply_search_matches(query, matches, jump_to_first, cx);
                }
            })
            .ok();
        }));
    }

    fn apply_search_matches(
        &mut self,
        query: String,
        matches: Vec<usize>,
        jump_to_first: bool,
        cx: &mut Context<Self>,
    ) {
        self.set_matches(matches);
        log::debug!(
            "GraphView::search: query={:?} matches={}",
            query,
            self.filter_matches.len()
        );
        self.search_query = query.into();

        // No match yet but more history to search: load the next page, which
        // re-runs the search when it arrives.
        if self.filter_matches.is_empty() && !self.all_commits_loaded {
            cx.emit(GraphViewEvent::LoadMoreCommits);
        }
        if self.filter_matches.is_empty() {
            self.jump_when_found |= jump_to_first;
        } else if jump_to_first || self.jump_when_found {
            self.go_to_match(0, cx);
        }
        cx.notify();
    }

    /// Replaces the matches with those at `matches` in the commit list, staying
    /// on the one the user was on while it still matches.
    fn set_matches(&mut self, matches: Vec<usize>) {
        self.current_match = self
            .current_match_oid
            .and_then(|oid| {
                matches.iter().position(|commit_index| {
                    self.commits
                        .get(*commit_index)
                        .is_some_and(|commit| commit.oid == oid)
                })
            })
            .unwrap_or(0);
        self.filter_match_set_arc = Arc::new(matches.iter().copied().collect());
        self.filter_matches = matches;
    }

    /// Selects the `index`th match and scrolls to it.
    fn go_to_match(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(commit_index) = self.filter_matches.get(index).copied() else {
            return;
        };
        self.current_match = index;
        self.current_match_oid = self.commits.get(commit_index).map(|commit| commit.oid);
        if let Some(list_index) = self.list_index_for_commit_index(commit_index) {
            // In the middle, with the history around it, unless it is on screen.
            self.select_row(list_index, ScrollStrategy::Center, cx);
        }
    }

    /// Jump to the next search match, selecting and scrolling to it.
    fn jump_to_next_match(&mut self, cx: &mut Context<Self>) {
        let count = self.filter_matches.len();
        if count > 0 {
            self.go_to_match((self.current_match + 1) % count, cx);
        }
    }

    /// Jump to the previous search match.
    fn jump_to_prev_match(&mut self, cx: &mut Context<Self>) {
        let count = self.filter_matches.len();
        if count > 0 {
            self.go_to_match((self.current_match + count - 1) % count, cx);
        }
    }

    /// Moves the selection by one row, scrolling it into view.
    ///
    /// The workspace drives this from the `graph::*` actions: this crate sits
    /// below `rgitui_workspace` in the dependency graph and so cannot name them.
    pub fn select_next_row(&mut self, cx: &mut Context<Self>) {
        let total = self.total_list_items();
        let next = match self.selected_index {
            Some(index) if index + 1 < total => index + 1,
            None if total > 0 => 0,
            _ => return,
        };
        self.select_row(next, ScrollStrategy::Nearest, cx);
    }

    /// Moves the selection up one row, scrolling it into view.
    pub fn select_prev_row(&mut self, cx: &mut Context<Self>) {
        let next = match self.selected_index {
            Some(index) if index > 0 => index - 1,
            None if self.total_list_items() > 0 => 0,
            _ => return,
        };
        self.select_row(next, ScrollStrategy::Nearest, cx);
    }

    /// Selects the newest commit.
    pub fn select_first_row(&mut self, cx: &mut Context<Self>) {
        if self.total_list_items() > 0 {
            self.select_row(0, ScrollStrategy::Top, cx);
        }
    }

    /// Selects the oldest loaded commit.
    pub fn select_last_row(&mut self, cx: &mut Context<Self>) {
        let total = self.total_list_items();
        if total > 0 {
            self.select_row(total - 1, ScrollStrategy::Nearest, cx);
        }
    }

    /// Moves the selection down by a screenful of rows.
    pub fn select_page_down(&mut self, cx: &mut Context<Self>) {
        let Some(last) = self.total_list_items().checked_sub(1) else {
            return;
        };
        let from = self.selected_index.unwrap_or(0);
        self.select_row(
            (from + self.page_rows()).min(last),
            ScrollStrategy::Nearest,
            cx,
        );
    }

    /// Moves the selection up by a screenful of rows.
    pub fn select_page_up(&mut self, cx: &mut Context<Self>) {
        if self.total_list_items() == 0 {
            return;
        }
        let from = self.selected_index.unwrap_or(0);
        self.select_row(
            from.saturating_sub(self.page_rows()),
            ScrollStrategy::Nearest,
            cx,
        );
    }

    /// How many rows Page Up and Page Down move by: one less than fit, so the
    /// row at the edge stays in sight.
    fn page_rows(&self) -> usize {
        let viewport = self.scroll_handle.0.borrow().base_handle.bounds();
        page_rows(f32::from(viewport.size.height), self.row_height)
    }

    /// Asks for the next page of history because the user has scrolled close to
    /// the end of what is loaded.
    fn load_ahead(&mut self, cx: &mut Context<Self>) {
        let loaded = self.commits.len();
        if self.all_commits_loaded || self.loading_more || self.loaded_ahead_at == Some(loaded) {
            return;
        }
        self.loaded_ahead_at = Some(loaded);
        cx.emit(GraphViewEvent::LoadMoreCommits);
    }

    fn select_row(&mut self, index: usize, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.select_list_index(index, cx);
        self.scroll_handle.scroll_to_item(index, strategy);
    }

    /// Closes the search field, or dismisses the context menu.
    ///
    /// Also cancels an in-progress drag-to-rebase, which a stray Esc must not
    /// leave half-applied.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dragging_oid = None;
        self.drag_start_position = None;
        self.drag_moved = false;
        self.suppress_next_click = false;
        self.pending_scroll = None;

        if self.show_search {
            self.close_search(cx);
            self.graph_focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Copies the selected commit's SHA to the clipboard.
    pub fn copy_selected_sha(&mut self, cx: &mut Context<Self>) {
        if let Some(commit) = self.selected_commit() {
            let sha = commit.oid.to_string();
            cx.emit(GraphViewEvent::CopyCommitSha(sha));
        }
    }

    /// Copies the selected commit's message to the clipboard.
    pub fn copy_selected_message(&mut self, cx: &mut Context<Self>) {
        if let Some(commit) = self.selected_commit() {
            let message = commit.message.clone();
            cx.emit(GraphViewEvent::CopyCommitMessage(message));
        }
    }
}

impl GraphView {
    /// What to say where the commits would be: why they could not be read, how
    /// to get a first one, or that none match.
    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(error) = &self.load_error {
            return EmptyState::new(t!("graph.load_failed"))
                .icon(IconName::AlertTriangle)
                .description(error.translated())
                .action(
                    Button::new("graph-retry-load", t!("common.retry"))
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(GraphViewEvent::RetryLoad);
                        })),
                )
                .into_any_element();
        }
        if let Some(branch) = &self.unborn_branch {
            return EmptyState::new(t!("graph.no_commits_yet"))
                .icon(IconName::GitCommit)
                .description(t!("graph.no_commits_yet.hint", branch = branch))
                .into_any_element();
        }
        EmptyState::new(t!("graph.empty")).into_any_element()
    }
}

impl Render for GraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        log::trace!(
            "GraphView::render: commits={} graph_rows={} selected={:?}",
            self.commits.len(),
            self.graph_rows.len(),
            self.selected_index
        );
        let colors = cx.colors().clone();
        // Fixed heights are designed at the default UI font size and grow with
        // it, so a larger font never clips a row's text.
        let rem_size = window.rem_size();
        let header_h = scaled_px(HEADER_HEIGHT, rem_size);

        if self.total_list_items() == 0 {
            return div()
                .id("graph-view")
                .track_focus(&self.graph_focus)
                .key_context("GraphView")
                .v_flex()
                .size_full()
                .bg(colors.panel_background)
                // Header bar — consistent with other panels
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .h(header_h)
                        .pl(px(8.))
                        .pr(px(8.))
                        .gap(px(4.))
                        .items_center()
                        .bg(colors.toolbar_background)
                        .border_b_1()
                        .border_color(colors.border_variant)
                        .child(
                            Label::new(t!("graph.title"))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .child(div().flex_1().flex().items_center().justify_center().child(
                    // The list is empty while "my commits" reloads it, so
                    // say it is loading rather than that there is nothing.
                    if self.loading_more {
                        Spinner::new()
                            .size(SpinnerSize::Small)
                            .label(t!("graph.loading_more"))
                            .into_any_element()
                    } else {
                        self.render_empty_state(cx)
                    },
                ))
                .into_any_element();
        }

        // Extract colors before closure (can't call cx inside uniform_list closure)
        let selected_bg = colors.element_selected;
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let panel_bg = colors.panel_background;
        let border_color = colors.border_variant;
        let accent_border = colors.border_focused;
        let selected_border = colors.border_focused;

        // The match the search is on is tinted; the others are marked by the bar
        // and the text that matched, since a search can match most rows.
        let search_current_bg = colors.text_accent.opacity(0.16);
        let search_mark_bg = colors.text_accent.opacity(0.28);
        let search_bar_color = colors.text_accent.opacity(0.7);

        // Working tree row color (warning/yellow tint)
        let status_colors = cx.status();

        // HEAD emphasis: a tinted background and a solid marker bar. A detached
        // HEAD takes the warning colour the title bar, status bar and banner use
        // for it, so it cannot be mistaken for the blue of a selected row.
        let head_detached = self.head_detached;
        let head_color = if head_detached {
            status_colors.warning
        } else {
            accent_border
        };
        let head_row_bg = gpui::Hsla {
            a: if head_detached { 0.14 } else { 0.08 },
            ..head_color
        };
        let head_badge_text = if head_detached {
            t!("graph.head_detached")
        } else {
            SharedString::new_static("HEAD")
        };
        let working_tree_bg = gpui::Hsla {
            a: 0.06,
            ..status_colors.warning
        };
        let working_tree_border_color = gpui::Hsla {
            a: 0.6,
            ..status_colors.warning
        };
        let working_tree_node_color = status_colors.warning;
        let chip_warning = status_colors.warning;
        let head_branch = self.head_branch.clone();
        // Keyboard focus is shown on the cursor row only, and only while the
        // graph holds focus: the selection's background stays either way, the
        // bar is what says where `j`/`k` will land.
        let cursor_tab_color = if self.graph_focus.contains_focused(window, cx) {
            selected_border
        } else {
            gpui::transparent_black()
        };
        let avatar_fallback = AvatarFallback {
            background: colors.element_background,
            text: colors.text_muted,
        };

        // Cheap Arc clones
        let commits = self.commits.clone();
        let menu_oid = self.context_menu.as_ref().map(|menu| menu.oid);
        let search_query = self.search_query.clone();
        let graph_rows = self.graph_rows.clone();
        let row_text = self.row_text.clone();
        let selected_index = self.selected_index;
        let selected_rows = Arc::clone(&self.selected_rows);
        let worktree_infos = self.worktree_infos.clone();
        let worktree_row_positions = self.worktree_row_positions.clone();
        let virtual_rows_prefix = self.virtual_rows_prefix.clone();
        let view: WeakEntity<GraphView> = cx.weak_entity();

        let total_list_items = self.total_list_items();

        // Search state for the render closure — use pre-computed Arc for O(1) clone
        let filter_match_set = Arc::clone(&self.filter_match_set_arc);
        let current_match_index = if self.filter_matches.is_empty() {
            None
        } else {
            Some(self.filter_matches[self.current_match])
        };
        let has_search_query = self.show_search && !self.search_editor.read(cx).is_empty();
        let has_context_menu = self.context_menu.is_some();

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let graph_style = cx.global::<SettingsState>().settings().graph_style;
        let compact_mul = compactness.multiplier();
        let display = cx.global::<SettingsState>().settings().graph_display;
        // A `uniform_list` needs every row the same height: the constant is
        // scaled, not the rows measured.
        let row_height = f32::from(scaled_px(compactness.spacing(ROW_HEIGHT), rem_size));
        self.row_height = row_height;
        let sha_display_length = display.sha_length.min(40);
        let hash_col_width = f32::from(scaled_px(hash_column_width(sha_display_length), rem_size));
        // Relative dates move on with the clock, and nothing else redraws a
        // graph that sits idle.
        if self.date_tick.is_none() {
            self.date_tick = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                smol::Timer::after(DATE_TICK).await;
                this.update(cx, |this, cx| {
                    this.date_tick = None;
                    cx.notify();
                })
                .ok();
            }));
        }
        let GraphDisplaySettings {
            sha_length: _,
            author_column: show_author_column,
            author_email: show_author_email,
            date_column: show_date_column,
            absolute_dates: show_absolute_dates,
            avatars: show_avatars,
            lanes: show_graph_lanes,
            ref_badges: show_ref_badges,
        } = display;
        let (avatar_on_node, avatar_by_author) = avatar_placement(
            cx.global::<SettingsState>().settings().graph_node_style,
            show_avatars,
            show_graph_lanes,
        );
        let show_subject_column = cx.global::<SettingsState>().settings().show_subject_column;
        let column_widths = self.column_widths(cx);
        // The header's buttons are rem-sized, and lie over the end of the last
        // column, which is widened to hold them beside its label.
        let buttons_width = f32::from(scaled_px(HEADER_BUTTONS_WIDTH, rem_size));
        let last_column_width =
            buttons_width + f32::from(scaled_px(LAST_COLUMN_LABEL_WIDTH, rem_size));
        let date_col_width = column_widths.date.max(last_column_width);
        let my_commits_active = self.my_commits_active;
        let author_kind_filter = self.author_kind_filter;
        let mut author_width = column_widths.author;
        if show_author_email {
            author_width = author_width.max(180.0);
        }
        if !show_date_column {
            author_width = author_width.max(last_column_width);
        }

        let graph_max_width = column_widths.graph_max;
        // The budget below counts the hash column at its default width;
        // whatever it takes beyond that comes off the panel.
        let panel_width = f32::from(self.container_bounds.size.width)
            - (hash_col_width - SHORT_HASH_COLUMN_WIDTH);
        // In a narrow panel the subject is what must stay readable, so the
        // author and then the date columns stand down before it is squeezed
        // out. Measured against the graph's own width for the lanes on screen,
        // so the decision does not depend on the budget it feeds.
        let own_graph_width = if show_graph_lanes {
            graph_column_width(self.shown_lanes, graph_max_width)
        } else {
            0.0
        };
        let (show_author_column, show_date_column) = fit_meta_columns(
            panel_width,
            own_graph_width,
            show_subject_column,
            show_author_column.then_some(author_width),
            show_date_column.then_some(date_col_width),
        );
        // Worktree rows show their summary in a message column even when the
        // commit rows' one is hidden.
        let graph_budget = graph_width_budget(
            panel_width,
            show_author_column.then_some(author_width),
            show_date_column.then_some(date_col_width),
            show_subject_column || !worktree_row_positions.is_empty(),
        );
        // What the columns can still grow by before one of them would have to
        // stand down, so that dragging an edge never makes its column vanish.
        let room_to_grow = graph_budget.map_or(0.0, |budget| (budget - own_graph_width).max(0.0));
        // Space the author and date columns take, which the pending-changes
        // rows leave empty.
        let mut meta_width = 0.0;
        if show_author_column {
            meta_width += COLUMN_GAP + author_width;
        }
        if show_date_column {
            meta_width += COLUMN_GAP + date_col_width;
        }
        let graph_col_width = reserved_graph_column_width(
            self.shown_lanes,
            graph_budget.map_or(graph_max_width, |budget| graph_max_width.min(budget)),
        );
        // Lanes past the column's right edge are cut off; the rows fade their
        // last lanes and pin cut-off nodes to the edge so that reads as such.
        let graph_clipped = natural_graph_column_width(self.shown_lanes) > graph_col_width;
        let lanes_on_screen = Rc::clone(&self.lanes_on_screen);

        // Header row (not virtualized — always visible)
        let view_settings_toggle = cx.weak_entity();
        let view_my_commits_toggle = cx.weak_entity();
        let view_author_kind_toggle = cx.weak_entity();
        let resize_line = colors.border_focused;
        let mut header = div()
            .h_flex()
            .items_center()
            .w_full()
            .h(header_h)
            .pl(px(GRAPH_COLUMN_LEFT_INSET))
            .pr(px(ROW_PADDING_RIGHT))
            .bg(colors.toolbar_background)
            .border_b_1()
            .border_color(border_color)
            .on_drag_move::<AuthorColumnResize>(cx.listener(
                move |this, e: &gpui::DragMoveEvent<AuthorColumnResize>, _, cx| {
                    let mut right = f32::from(this.container_bounds.right()) - ROW_PADDING_RIGHT;
                    if show_date_column {
                        right -= COLUMN_GAP + date_col_width;
                    }
                    let width = dragged_column_width(
                        right,
                        f32::from(e.event.position.x),
                        author_width + room_to_grow,
                    );
                    this.resize_columns(cx, |widths| widths.author = width);
                },
            ))
            .on_drag_move::<GraphColumnResize>(cx.listener(
                |this, e: &gpui::DragMoveEvent<GraphColumnResize>, _, cx| {
                    let column_left = this.container_bounds.left() + px(GRAPH_COLUMN_LEFT_INSET);
                    let new_w = f32::from(e.event.position.x - column_left)
                        .clamp(MIN_GRAPH_COLUMN_WIDTH, MAX_GRAPH_COLUMN_WIDTH);
                    this.resize_columns(cx, |widths| widths.graph_max = new_w);
                },
            ))
            .on_drag_move::<DateColumnResize>(cx.listener(
                move |this, e: &gpui::DragMoveEvent<DateColumnResize>, _, cx| {
                    let width = dragged_column_width(
                        f32::from(this.container_bounds.right()) - ROW_PADDING_RIGHT,
                        f32::from(e.event.position.x),
                        date_col_width + room_to_grow,
                    );
                    this.resize_columns(cx, |widths| widths.date = width);
                },
            ))
            // A resize drag ends with the button's release, wherever the
            // pointer is by then: over the header or anywhere else.
            .capture_any_mouse_up(cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                this.finish_column_resize(cx);
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                    this.finish_column_resize(cx);
                }),
            )
            .when(show_graph_lanes, |el| {
                el.child(
                    div()
                        .relative()
                        .w(px(graph_col_width))
                        .h_full()
                        .flex_shrink_0()
                        .child(
                            div().size_full().overflow_hidden().h_flex().child(
                                Label::new(t!("graph.title"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(
                            column_resize_handle("graph-resize-handle", resize_line)
                                .right(px(-4.))
                                .tooltip(Tooltip::text(t!("graph.resize_hint")))
                                .on_drag(GraphColumnResize, |val, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.new(|_| val.clone())
                                })
                                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                    if event.click_count() == 2 {
                                        this.reset_column_width(cx, |widths, defaults| {
                                            widths.graph_max = defaults.graph_max;
                                        });
                                    }
                                })),
                        ),
                )
            })
            .child(div().w(px(GRIP_WIDTH)).flex_shrink_0())
            .child(
                div().w(px(hash_col_width)).flex_shrink_0().child(
                    Label::new(t!("graph.column.hash"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .child({
                // The filters are stated where the list they narrow is
                // labelled, not in a toast that is gone a moment later.
                let author_kind_label = match author_kind_filter {
                    AuthorKindFilter::All => None,
                    AuthorKindFilter::Agents => Some(t!("graph.author_kind.agents_active")),
                    AuthorKindFilter::Humans => Some(t!("graph.author_kind.humans_active")),
                };
                let filters = my_commits_active
                    .then(|| t!("graph.my_commits.active"))
                    .into_iter()
                    .chain(author_kind_label);
                div()
                    .flex_1()
                    .min_w_0()
                    .h_flex()
                    .gap_2()
                    .when(show_subject_column, |el| {
                        el.child(
                            Label::new(t!("graph.column.message"))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .children(filters.map(|label| {
                        div().min_w_0().child(
                            Label::new(label)
                                .size(LabelSize::XSmall)
                                .color(Color::Accent)
                                .truncate(),
                        )
                    }))
            });

        let my_commits_tooltip: SharedString = if my_commits_active {
            t!("graph.my_commits.on")
        } else {
            t!("graph.my_commits.off")
        };
        // A short state and, under it, what a click does: one sentence of
        // both ran off the window from a button this close to its edge.
        let (author_kind_tooltip, author_kind_hint): (SharedString, SharedString) =
            match author_kind_filter {
                AuthorKindFilter::All => (
                    t!("graph.author_kind.all"),
                    t!("graph.author_kind.all_hint"),
                ),
                AuthorKindFilter::Agents => (
                    t!("graph.author_kind.agents"),
                    t!("graph.author_kind.agents_hint"),
                ),
                AuthorKindFilter::Humans => (
                    t!("graph.author_kind.humans"),
                    t!("graph.author_kind.humans_hint"),
                ),
            };

        let buttons = div()
            .flex()
            .flex_row()
            .flex_none()
            .child(
                IconButton::new("my-commits-btn", IconName::User)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .selected(my_commits_active)
                    .tooltip(my_commits_tooltip)
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        view_my_commits_toggle
                            .update(cx, |this: &mut GraphView, cx| {
                                this.my_commits_active = !this.my_commits_active;
                                cx.emit(GraphViewEvent::ToggleMyCommits);
                                cx.notify();
                            })
                            .ok();
                    }),
            )
            .child(
                IconButton::new("author-kind-btn", IconName::Sparkle)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .selected(author_kind_filter != AuthorKindFilter::All)
                    .tooltip_fn(Tooltip::with_meta(author_kind_tooltip, author_kind_hint))
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        view_author_kind_toggle
                            .update(cx, |this: &mut GraphView, cx| {
                                let next = this.author_kind_filter.next();
                                this.set_author_kind_filter(next, cx);
                            })
                            .ok();
                    }),
            )
            .child(
                div()
                    .id("settings-gear-slot")
                    .flex_shrink_0()
                    .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                        this.settings_button_hovered = *hovered;
                    }))
                    .child(
                        IconButton::new("settings-gear-btn", IconName::Settings)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .selected(self.show_settings_popover)
                            .tooltip(t!("graph.display.title"))
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                cx.stop_propagation();
                                view_settings_toggle
                                    .update(cx, |this: &mut GraphView, cx| {
                                        this.show_settings_popover = !this.show_settings_popover;
                                        cx.notify();
                                    })
                                    .ok();
                            }),
                    ),
            );
        let mut buttons = Some(buttons);

        if show_author_column {
            let resize = column_resize_handle("author-resize-handle", resize_line)
                .on_drag(AuthorColumnResize, |val, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| val.clone())
                })
                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        this.reset_column_width(cx, |widths, defaults| {
                            widths.author = defaults.author;
                        });
                    }
                }));
            header = header.child(meta_column_header(
                t!("graph.column.author"),
                author_width,
                resize,
                buttons.take_if(|_| !show_date_column),
            ));
        }

        if show_date_column {
            let resize = column_resize_handle("date-resize-handle", resize_line)
                .on_drag(DateColumnResize, |val, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| val.clone())
                })
                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        this.reset_column_width(cx, |widths, defaults| {
                            widths.date = defaults.date;
                        });
                    }
                }));
            header = header.child(meta_column_header(
                t!("graph.column.date"),
                date_col_width,
                resize,
                buttons.take(),
            ));
        }
        // With neither column the buttons end the message column's header.
        header = header.children(buttons);

        let now_utc = chrono::Utc::now();
        let date_labels = RefCell::new(DateLabels::default());

        // The virtualized list
        // Capture drag state for drag-to-rebase grip rendering.
        let dragging_oid = self.dragging_oid;
        let can_load_more = !self.all_commits_loaded && !self.commits.is_empty();
        let loading_more = self.loading_more;
        let load_more_hover = colors.ghost_element_hover;
        let load_more_active = colors.ghost_element_active;
        // Room the message column has for chips and the subject, at the default
        // UI font size.
        let message_width = (panel_width - ROW_FIXED_WIDTH - graph_col_width - meta_width)
            / f32::from(scaled_px(1.0, rem_size));
        let list = uniform_list(
            "graph-commit-list",
            // The row that loads more ends the list.
            total_list_items + usize::from(can_load_more),
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                // Measured here rather than in `render` because only the list
                // knows which rows it is about to show, after any pending
                // scroll-to-item has been applied. The resize is deferred:
                // the view can't be invalidated while the window is drawing.
                // The list also renders item 0 on its own to measure the row
                // height; that call says nothing about what is on screen.
                let is_measuring_call = range == (0..1) && total_list_items > 1;
                if !is_measuring_call {
                    let lanes = lanes_in_view(
                        range.clone(),
                        &graph_rows,
                        &virtual_rows_prefix,
                        &worktree_row_positions,
                    );
                    if lanes_on_screen.replace(lanes) != lanes {
                        let view = view.clone();
                        cx.defer(move |cx| {
                            view.update(cx, |this, cx| this.fit_graph_to_lanes(lanes, cx))
                                .ok();
                        });
                    }
                    if can_load_more
                        && !loading_more
                        && range.start > 0
                        && range.end + LOAD_AHEAD_ROWS >= total_list_items
                    {
                        let view = view.clone();
                        cx.defer(move |cx| {
                            view.update(cx, |this, cx| this.load_ahead(cx)).ok();
                        });
                    }
                }
                range
                    .map(|i| {
                        if i == total_list_items {
                            return load_more_row(
                                loading_more,
                                row_height,
                                load_more_hover,
                                load_more_active,
                                view.clone(),
                            );
                        }
                        if let Some(position) = worktree_row_positions
                            .iter()
                            .find(|position| position.list_index == i)
                        {
                            let info = &worktree_infos[position.worktree_idx];
                            let is_orphan = info.head_oid.is_none();
                            let unloaded_head = unloaded_worktree_head(position, info, &commits);
                            let row_node_color = if info.is_current || is_orphan {
                                working_tree_node_color
                            } else {
                                cx.colors().lane(position.color_index)
                            };
                            // The checkout in view is tinted; another one is
                            // told apart by its lane's colour alone, or a few
                            // agents at work would light up half the graph.
                            let row_bg = if info.is_current {
                                working_tree_bg
                            } else {
                                panel_bg
                            };
                            let row_border_color = if info.is_current || is_orphan {
                                working_tree_border_color
                            } else {
                                gpui::Hsla {
                                    a: 0.6,
                                    ..row_node_color
                                }
                            };
                            // The worktree virtual row sits immediately above its
                            // HEAD commit. We need to draw vertical lines at every
                            // lane that is active in the row above the HEAD so
                            // parallel branches aren't cut off by the worktree row.
                            // Those lanes appear in the HEAD's edges as either
                            // straight pass-throughs (from_lane == to_lane) or as
                            // merge-in edges converging into the HEAD's dot
                            // (to_lane == HEAD's node_lane). In both cases the
                            // source lane is drawn full-height at the worktree row;
                            // any bend happens at the HEAD's row below.
                            let mut pass_through_edges =
                                worktree_pass_through_edges(position, &graph_rows);
                            pass_through_edges
                                .retain(|edge| edge_reaches_column(edge, graph_col_width));

                            return render_working_tree_row(
                                WorkingTreeRowParams {
                                list_index: i,
                                selected: selected_index == Some(i),
                                staged_count: info.staged_count,
                                unstaged_count: info.unstaged_count,
                                combined_breakdown: info.combined_breakdown.clone(),
                                worktree_name: info.name.clone(),
                                branch_name: info.branch.clone(),
                                head_detached: info.head_detached,
                                is_current_worktree: info.is_current,
                                is_orphan_worktree: is_orphan,
                                pass_through_edges,
                                row_height,
                                graph_col_width,
                                hash_col_width,
                                graph_clipped,
                                working_tree_bg: row_bg,
                                working_tree_border_color: row_border_color,
                                node_color: row_node_color,
                                selected_bg,
                                hover_bg,
                                active_bg,
                                panel_bg,
                                selected_border,
                                view: view.clone(),
                                meta_width,
                                show_graph_lanes,
                                avatar_on_node,
                                compact_mul,
                                has_context_menu,
                                graph_style,
                                node_lane: position.node_lane,
                                parent_lane: position.parent_lane,
                                unloaded_head,
                                },
                                cx,
                            );
                        }

                        let vr_count = virtual_rows_prefix.get(i).copied().unwrap_or(0);
                        let commit_idx = i - vr_count;
                        if commit_idx >= commits.len()
                            || commit_idx >= graph_rows.len()
                            || commit_idx >= row_text.len()
                        {
                            return div().into_any_element();
                        }
                        let commit = &commits[commit_idx];
                        let text = &row_text[commit_idx];
                        let oid = commit.oid;
                        let graph_row = &graph_rows[commit_idx];
                        // Every member of a multi-selection is highlighted the same
                        // way as a lone selection; the cursor is `selected_index`.
                        let selected = selected_index == Some(i) || selected_rows.contains(&i);
                        let is_current_match = current_match_index == Some(commit_idx);
                        let is_any_match = has_search_query && filter_match_set.contains(&commit_idx);
                        let is_head_row = graph_row.is_head;
                        let is_merge_commit = graph_row.is_merge;

                        let row_base_bg = if is_head_row {
                            head_row_bg
                        } else {
                            panel_bg
                        };
                        let bg = if selected {
                            selected_bg
                        } else if is_current_match {
                            search_current_bg
                        } else if menu_oid == Some(oid) {
                            hover_bg
                        } else {
                            row_base_bg
                        };
                        let row_hover_bg = if selected { selected_bg } else { hover_bg };
                        let row_active_bg = if selected { selected_bg } else { active_bg };

                        let graph_width = graph_col_width;
                        let node_lane = graph_row.node_lane;
                        let (node_x, node_pinned) = node_center_x(node_lane, graph_width);

                        let node_color = cx.colors().lane(graph_row.node_color);
                        let has_virtual_parent_above = worktree_targets_commit_immediately_above(
                            &worktree_row_positions,
                            i,
                            commit_idx,
                        );
                        let has_incoming = graph_row.has_incoming || has_virtual_parent_above;

                        let initials = text.initials.clone();

                        let mut chips_width = 0.0;
                        let ref_chips = if show_ref_badges && !commit.refs.is_empty() {
                            let row_refs = ordered_row_refs(
                                &commit.refs,
                                head_branch.as_deref(),
                                head_detached,
                            );
                            chips_width = row_refs_width(&row_refs, &head_badge_text);
                            render_row_refs(
                                i,
                                &row_refs,
                                &head_badge_text,
                                ChipColors {
                                    lane: node_color,
                                    warning: chip_warning,
                                },
                            )
                        } else {
                            Vec::new()
                        };

                        let hash_display: SharedString = match sha_display_length {
                            0 => text.short_id.clone(),
                            40 => format!("{}", commit.oid).into(),
                            n => {
                                let full = format!("{}", commit.oid);
                                full[..((n as usize).min(full.len()))].to_string().into()
                            }
                        };
                        let summary = text.summary.clone();
                        let author_email = text.author_email.clone();
                        let time_str = date_labels.borrow_mut().label(
                            &commit.time,
                            now_utc,
                            show_absolute_dates,
                        );
                        let commit_time = commit.time;

                        // The canvas reads its edges from the shared rows when it
                        // paints, rather than taking a copy of them per row.
                        let rows_for_canvas = Arc::clone(&graph_rows);
                        let row_bg_for_canvas = bg;
                        // A merge is a join between lanes rather than somebody's
                        // work, so it stays a small node; its author is named in
                        // the author column.
                        let avatar_here = avatar_on_node && (is_head_row || !is_merge_commit);

                        let view_clone = view.clone();
                        let view_ctx_menu = view.clone();

                        // The bar marks the keyboard cursor; HEAD is marked by
                        // its chip and its row tint, so the two never show as
                        // two identical bars. With the lanes hidden, a faint
                        // bar is all that is left of the commit's lane colour.
                        let left_tab_color = if selected_index == Some(i) {
                            cursor_tab_color
                        } else if is_any_match {
                            search_bar_color
                        } else if !show_graph_lanes {
                            gpui::Hsla {
                                a: 0.4,
                                ..node_color
                            }
                        } else {
                            gpui::transparent_black()
                        };

                        let mut row = div()
                            .id(ElementId::NamedInteger("commit-row".into(), i as u64))
                            .group(COMMIT_ROW_GROUP)
                            .h_flex()
                            .items_center()
                            .h(px(row_height))
                            .w_full()
                            .pr(px(ROW_PADDING_RIGHT))
                            .bg(bg)
                            .cursor(CursorStyle::PointingHand)
                            .when(!has_context_menu, |el| {
                                el.hover(move |s| s.bg(row_hover_bg))
                            })
                            .active(move |s| s.bg(row_active_bg))
                            .on_click(
                                move |event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                    view_clone
                                        .update(cx, |this, cx| {
                                            // Suppress click if a drag-to-rebase was just completed.
                                            if this.suppress_next_click {
                                                this.suppress_next_click = false;
                                                cx.notify();
                                                return;
                                            }
                                            this.dismiss_context_menu(cx);
                                            let modifiers = event.modifiers();
                                            if event.click_count() >= 2 {
                                                cx.emit(GraphViewEvent::CommitActivated(oid));
                                            } else if modifiers.shift {
                                                this.extend_selection_to_list_index(i, cx);
                                            } else if modifiers.secondary(cx) {
                                                this.toggle_selection_at_list_index(i, cx);
                                            } else {
                                                this.select_list_index(i, cx);
                                            }
                                        })
                                        .ok();
                                },
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                move |event: &MouseDownEvent,
                                      _window: &mut Window,
                                      cx: &mut App| {
                                    view_ctx_menu
                                        .update(cx, |this, cx| {
                                            this.show_context_menu(oid, event.position, cx);
                                        })
                                        .ok();
                                },
                            )
                            .child(
                                div()
                                    .w(px(3.))
                                    .h_full()
                                    .flex_shrink_0()
                                    .bg(left_tab_color),
                            )
                            .child(div().w(px(5.)).flex_shrink_0());

                        // Graph column with canvas + avatar overlay
                        if show_graph_lanes {
                        row = row.child(
                            div()
                                .relative()
                                .w(px(graph_width))
                                .flex_shrink_0()
                                .h_full()
                                .child(
                                    canvas(
                                        |_bounds: Bounds<Pixels>,
                                         _window: &mut Window,
                                         _cx: &mut App| {},
                                        move |bounds: Bounds<Pixels>,
                                              _: (),
                                              window: &mut Window,
                                              cx: &mut App| {
                                            let lanes = cx.colors().lanes;
                                            window.with_content_mask(Some(graph_cell_mask(bounds)), |window| {
                                                let origin = bounds.origin;
                                                let h = bounds.size.height;
                                                let mid_y = px(row_height / 2.0);
                                                let node_x_px = px(node_x);

                                                // 1. Approach segment: incoming line from the row above to the
                                                // node. A pinned node isn't on its lane, so it has none.
                                                if has_incoming && !node_pinned {
                                                    paint_vertical_lane(
                                                        window,
                                                        origin.x + node_x_px,
                                                        origin.y,
                                                        origin.y + mid_y,
                                                        node_color,
                                                    );
                                                }

                                                // 2. Draw all edges (pass-throughs + outgoing from dot).
                                                for edge in rows_for_canvas[commit_idx]
                                                    .edges
                                                    .iter()
                                                    .filter(|edge| edge_reaches_column(edge, graph_col_width))
                                                {
                                                    let from_x = px(lane_center_x(edge.from_lane));
                                                    let to_x = px(lane_center_x(edge.to_lane));
                                                    let mut color =
                                                        lanes[edge.color_index % lanes.len()];
                                                    if edge.is_merge {
                                                        color.a *= 0.85;
                                                    }
                                                    let edge_background: Background = if graph_clipped {
                                                        clipped_line_background(
                                                            color,
                                                            f32::from(from_x),
                                                            f32::from(to_x),
                                                            graph_width,
                                                        )
                                                    } else {
                                                        color.into()
                                                    };

                                                    let stroke = edge_stroke(edge, node_lane);
                                                    let start_y = if stroke.top_lane.is_some() {
                                                        origin.y
                                                    } else {
                                                        origin.y + mid_y
                                                    };
                                                    let end_y = origin.y + h;

                                                    if stroke.shape == EdgeShape::Straight {
                                                        paint_vertical_lane(
                                                            window,
                                                            origin.x + from_x,
                                                            start_y,
                                                            end_y,
                                                            edge_background,
                                                        );
                                                        continue;
                                                    }

                                                    let (change, end_y) = match stroke.shape {
                                                        EdgeShape::IntoNode => {
                                                            (LaneChange::IntoNode, origin.y + mid_y)
                                                        }
                                                        _ => (LaneChange::OutOfNode, end_y),
                                                    };
                                                    paint::paint_lane_change(
                                                        window,
                                                        graph_style,
                                                        change,
                                                        point(origin.x + from_x, start_y),
                                                        point(origin.x + to_x, end_y),
                                                        px(GRAPH_EDGE_STROKE),
                                                        edge_background,
                                                    );
                                                }

                                                let cx_x = origin.x + node_x_px;
                                                let cy_y = origin.y + mid_y;
                                                let kind = if is_head_row {
                                                    NodeKind::Head
                                                } else if is_merge_commit {
                                                    NodeKind::Merge
                                                } else {
                                                    NodeKind::Normal
                                                };
                                                // An avatar on the node is the node: it is
                                                // opaque and covers the lines that end at the
                                                // centre. HEAD's has a halo around it.
                                                if avatar_here {
                                                    if is_head_row {
                                                        let halo = head_avatar_halo_radius(compact_mul);
                                                        clear_node(window, point(cx_x, cy_y), px(halo), panel_bg, row_bg_for_canvas);
                                                        paint::paint_ring(
                                                            window,
                                                            point(cx_x, cy_y),
                                                            px(halo),
                                                            px(HEAD_HALO_STROKE),
                                                            node_color.opacity(0.55),
                                                            BorderStyle::Solid,
                                                        );
                                                    }
                                                } else {
                                                    // Clears the lines ending at the node from
                                                    // inside its halo, so the ring reads as a
                                                    // ring. A plain dot covers them itself.
                                                    if let Some(clear_r) = node_clear_radius(kind, compact_mul) {
                                                        clear_node(window, point(cx_x, cy_y), px(clear_r), panel_bg, row_bg_for_canvas);
                                                    }
                                                    paint_node_dot(window, point(cx_x, cy_y), kind, compact_mul, node_color);
                                                }

                                                if node_pinned {
                                                    paint_pinned_marker(window, point(cx_x, cy_y), node_color);
                                                }
                                            });
                                        },
                                    )
                                    .size_full(),
                                )
                                .when(avatar_here, |cell| {
                                    let avatar_url = shown_avatar_url(&author_email, cx);
                                    let (left, top, size) =
                                        graph_avatar_bounds(node_x, row_height, compact_mul);
                                    // Ringed in the lane's colour, which ties the
                                    // avatar to its line, and opaque under the
                                    // image so the lines ending here don't show.
                                    cell.child(
                                        div().size(px(size)).rounded_full().bg(panel_bg).border_2().border_color(node_color).child(render_author_avatar(
                                            avatar_url,
                                            initials.clone(),
                                            avatar_fallback,
                                            size - 2.0 * GRAPH_AVATAR_RING,
                                        ))
                                        .absolute()
                                        .left(px(left))
                                        .top(px(top))
                                        .when(node_pinned, |el| el.opacity(0.7)),
                                    )
                                })
                        );
                        }

                        // ── Drag-to-rebase grip ──────────────────────────────────
                        let is_dragging_this = dragging_oid == Some(oid);
                        let grip_tooltip = Tooltip::text(t!("graph.drag_to_rebase"));
                        let entity_for_grip = view.clone();
                        let oid_for_grip = oid;
                        row = row.child(
                            div()
                                .id(ElementId::NamedInteger("rebase-grip".into(), i as u64))
                                .w(px(GRIP_WIDTH))
                                .h_full()
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .cursor(CursorStyle::OpenHand)
                                .opacity(if is_dragging_this { 0.5 } else { 0.0 })
                                .group_hover(COMMIT_ROW_GROUP, |s| s.opacity(0.5))
                                .hover(|s| s.opacity(1.0))
                                .tooltip(grip_tooltip)
                                .child(
                                    Icon::new(IconName::GripVertical)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                                        entity_for_grip
                                            .update(cx, |this, cx| {
                                                this.start_drag(oid_for_grip, event.position, cx);
                                            })
                                            .ok();
                                    },
                                ),
                        );

                        row = row.child(
                            div().w(px(hash_col_width)).flex_shrink_0().code_font_family(cx).child(
                                Label::new(hash_display)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .weight(gpui::FontWeight::MEDIUM)
                                    .truncate(),
                            ),
                        );

                        if show_subject_column {
                            let mut message_col = div()
                                .flex_1()
                                .min_w_0()
                                .h_flex()
                                .items_center()
                                .gap(px(6.))
                                .overflow_x_hidden();

                            message_col = message_col.children(ref_chips);

                            // The subject is the one thing on the row to read, so
                            // it takes whatever the chips leave and truncates last.
                            // A merge's says little that its lines don't.
                            let subject_color = if is_merge_commit {
                                Color::Muted
                            } else {
                                Color::Default
                            };
                            let marks = if is_any_match {
                                match_ranges(&summary, &search_query)
                            } else {
                                Vec::new()
                            };
                            let mut icons_width = 0.0;
                            if text.agent.is_some() {
                                icons_width += 18.0;
                            }
                            if commit.is_signed {
                                icons_width += 18.0;
                            }
                            let subject = div()
                                .id(ElementId::NamedInteger("graph-subject".into(), i as u64))
                                .flex_1()
                                .min_w_0()
                                .when(
                                    subject_may_be_cut(
                                        &summary,
                                        message_width - chips_width - icons_width,
                                    ),
                                    |el| el.tooltip(Tooltip::text(summary.clone())),
                                );
                            message_col = message_col.child(if marks.is_empty() {
                                subject.child(
                                    Label::new(summary)
                                        .size(LabelSize::Small)
                                        .color(subject_color)
                                        .truncate(),
                                )
                            } else {
                                let mark = HighlightStyle {
                                    background_color: Some(search_mark_bg),
                                    ..Default::default()
                                };
                                subject.child(
                                    div()
                                        .text_sm()
                                        .text_color(subject_color.color(cx))
                                        .truncate()
                                        .child(StyledText::new(summary).with_highlights(
                                            marks.into_iter().map(|range| (range, mark)),
                                        )),
                                )
                            });

                            // An agent's hand in the commit, named on hover.
                            if let Some(agent) = text.agent.clone() {
                                message_col = message_col.child(
                                    div()
                                        .id(ElementId::NamedInteger("graph-agent".into(), i as u64))
                                        .flex_none()
                                        .tooltip(Tooltip::text(t!("graph.agent.tooltip", agent = agent)))
                                        .child(
                                            Icon::new(IconName::Sparkle)
                                                .size(IconSize::XSmall)
                                                .color(Color::Accent),
                                        ),
                                );
                            }

                            // A signature is worth knowing, not worth a badge
                            // competing with the refs: a quiet lock after the
                            // subject, explained on hover.
                            if commit.is_signed {
                                message_col = message_col.child(
                                    div()
                                        .id(ElementId::NamedInteger("graph-signed".into(), i as u64))
                                        .flex_none()
                                        .tooltip(Tooltip::text(t!("detail.gpg.tooltip")))
                                        .child(
                                            Icon::new(IconName::Lock)
                                                .size(IconSize::XSmall)
                                                .color(Color::Muted),
                                        ),
                                );
                            }

                            row = row.child(message_col);
                        } else {
                            // Keeps the columns after it under their headers.
                            row = row.child(div().flex_1());
                        }

                        // Author column (conditional)
                        if show_author_column {
                            let author_display = if show_author_email {
                                text.author_with_email.clone()
                            } else {
                                text.author.clone()
                            };
                            let author_tooltip = text.author_with_email.clone();
                            row = row.child(
                                div()
                                    .id(ElementId::NamedInteger("graph-author".into(), i as u64))
                                    .w(px(author_width))
                                    .flex_shrink_0()
                                    .ml(px(COLUMN_GAP))
                                    .px(px(4.))
                                    .h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .overflow_x_hidden()
                                    .tooltip(Tooltip::text(author_tooltip))
                                    .when(avatar_by_author, |el| {
                                        let avatar_url = shown_avatar_url(&author_email, cx);
                                        el.child(render_author_avatar(
                                            avatar_url,
                                            initials.clone(),
                                            avatar_fallback,
                                            AUTHOR_AVATAR_SIZE * compact_mul,
                                        ))
                                    })
                                    .child(
                                        div().min_w_0().child(
                                            Label::new(author_display)
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted)
                                                .truncate(),
                                        ),
                                    ),
                            );
                        }

                        // Date column (conditional)
                        if show_date_column {
                            row = row.child(
                                div()
                                    .id(ElementId::NamedInteger("graph-date".into(), i as u64))
                                    .w(px(date_col_width))
                                    .flex_shrink_0()
                                    .ml(px(COLUMN_GAP))
                                    .px(px(4.))
                                    .h_flex()
                                    .items_center()
                                    .overflow_x_hidden()
                                    // Formatted only when the tooltip opens.
                                    .tooltip(move |window, cx| {
                                        Tooltip::text(format_full_date(&commit_time))(window, cx)
                                    })
                                    .child(
                                        Label::new(time_str)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            );
                        }

                        row.into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        // Track container bounds so we can convert window-relative click positions
        // to container-relative coordinates for context menu placement.
        let view_bounds = cx.weak_entity();
        let bounds_tracker = canvas(
            {
                let view_bounds = view_bounds.clone();
                move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                    let width_changed = view_bounds
                        .update(cx, |this: &mut GraphView, _| {
                            let width_changed =
                                this.container_bounds.size.width != bounds.size.width;
                            this.container_bounds = bounds;
                            width_changed
                        })
                        .unwrap_or(false);
                    // The graph column's width budget is read from these
                    // bounds, so a new panel width needs another render.
                    // Deferred: the view can't be invalidated mid-draw.
                    if width_changed {
                        let view_bounds = view_bounds.clone();
                        cx.defer(move |cx| {
                            view_bounds.update(cx, |_, cx| cx.notify()).ok();
                        });
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        let mut container = div()
            .id("graph-view")
            .track_focus(&self.graph_focus)
            // Bindings scoped to `GraphView` resolve to `graph::*` actions the
            // workspace root handles; this crate cannot name them itself.
            .key_context("GraphView")
            .relative()
            .v_flex()
            .size_full()
            .overflow_hidden()
            .bg(panel_bg)
            .child(bounds_tracker)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                // Focus the graph when clicked (for keyboard navigation)
                this.graph_focus.focus(window, cx);
                cx.notify();
            }))
            // Drag-to-rebase: track mouse moves while a commit drag is in progress.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.dragging_oid.is_some() {
                    this.update_drag(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, _, cx| {
                    if this.dragging_oid.is_some() {
                        this.update_drag(event.position, cx);
                        this.end_drag(cx);
                    }
                }),
            )
            .child(header);

        // Search bar (shown when search is active)
        if self.show_search {
            let no_matches =
                !self.search_editor.read(cx).is_empty() && self.filter_matches.is_empty();
            // Older history is paged in until something matches.
            let still_searching = self.loading_more || self.layout_task.is_some();
            let match_count_text: SharedString = if self.search_editor.read(cx).is_empty() {
                String::new().into()
            } else if no_matches && still_searching {
                t!("graph.search.loading")
            } else if no_matches {
                t!("graph.no_matches")
            } else {
                format!("{}/{}", self.current_match + 1, self.filter_matches.len()).into()
            };
            let match_count_color = if no_matches && !still_searching {
                Color::Warning
            } else {
                Color::Muted
            };

            let view_prev = cx.weak_entity();
            let view_next = cx.weak_entity();
            let has_matches = !self.filter_matches.is_empty();

            let search_bar = div()
                .id("search-bar-container")
                .on_click(|_: &ClickEvent, _, cx: &mut App| {
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx: &mut App| {
                    cx.stop_propagation();
                })
                .h_flex()
                .items_center()
                .w_full()
                .h(scaled_px(SEARCH_BAR_HEIGHT, rem_size))
                .flex_shrink_0()
                .pl(px(8.))
                .pr(px(4.))
                .gap_2()
                .bg(colors.surface_background)
                .border_b_1()
                .border_color(colors.border_variant)
                .child(
                    Icon::new(IconName::Search)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(div().flex_1().child(self.search_editor.clone()))
                .child(
                    Label::new(match_count_text)
                        .size(LabelSize::XSmall)
                        .color(match_count_color),
                )
                .child(
                    IconButton::new("search-prev", IconName::ChevronUp)
                        .size(ButtonSize::Compact)
                        .disabled(!has_matches)
                        .tooltip(t!("graph.search.previous"))
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            view_prev
                                .update(cx, |this: &mut GraphView, cx| {
                                    this.jump_to_prev_match(cx);
                                })
                                .ok();
                        }),
                )
                .child(
                    IconButton::new("search-next", IconName::ChevronDown)
                        .size(ButtonSize::Compact)
                        .disabled(!has_matches)
                        .tooltip(t!("graph.search.next"))
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            view_next
                                .update(cx, |this: &mut GraphView, cx| {
                                    this.jump_to_next_match(cx);
                                })
                                .ok();
                        }),
                );

            container = container.child(search_bar);
        }

        // A commit being paged for can take a while to arrive in a long history,
        // and until it does nothing else says the click was heard.
        if let Some(pending) = self.pending_scroll {
            let hash = short_hash(pending.oid);
            container = container.child(
                div()
                    .h_flex()
                    .w_full()
                    .h(scaled_px(SEARCH_BAR_HEIGHT, rem_size))
                    .flex_shrink_0()
                    .pl(px(8.))
                    .pr(px(4.))
                    .gap_2()
                    .bg(colors.surface_background)
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        div().flex_1().min_w_0().child(
                            Spinner::new()
                                .size(SpinnerSize::Small)
                                .label(t!("graph.reveal.loading", hash = hash)),
                        ),
                    )
                    .child(
                        IconButton::new("stop-reveal", IconName::X)
                            .size(ButtonSize::Compact)
                            .tooltip(t!("graph.reveal.stop"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.cancel_reveal(cx);
                            })),
                    ),
            );
        }

        container = container
            .child(list)
            .child(Scrollbar::vertical("graph-scrollbar", self.scroll_handle.clone()).overlay());

        // Context menu overlay
        if let Some(ref menu_state) = self.context_menu {
            if let Some(commit) = self
                .commits
                .iter()
                .find(|commit| commit.oid == menu_state.oid)
            {
                let weak = cx.weak_entity();
                let mut menu = ContextMenu::new().min_width(CONTEXT_MENU_WIDTH);
                for (index, group) in self.menu_groups(commit).into_iter().enumerate() {
                    if index > 0 {
                        menu = menu.separator();
                    }
                    for item in group {
                        // Built here rather than in the click handler so the
                        // entry keeps the commit the menu was opened on.
                        let event = item.action.event(commit);
                        let weak = weak.clone();
                        menu = menu.item(
                            ContextMenuItem::new(item.label)
                                .icon(item.icon)
                                .destructive(item.destructive)
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    let event = event.clone();
                                    weak.update(cx, |this: &mut GraphView, cx| {
                                        this.context_menu = None;
                                        cx.emit(event);
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        );
                    }
                }

                let weak = cx.weak_entity();
                container = container.child(menu.open_at(menu_state.position, move |_, cx| {
                    weak.update(cx, |this, cx| this.dismiss_context_menu(cx))
                        .ok();
                }));
            }
        }

        // Settings popover overlay
        if self.show_settings_popover {
            let node_style = cx.global::<SettingsState>().settings().graph_node_style;
            let sha_length_label: SharedString = match display.sha_length {
                0 => t!("graph.display.sha_short"),
                40 => t!("graph.display.sha_full"),
                n => t!("graph.display.sha_chars", length = n),
            };
            let separator = || {
                div()
                    .w_full()
                    .h(px(1.))
                    .my(px(2.))
                    .bg(colors.border_variant)
            };

            let popover = div()
                .id("graph-settings-popover")
                .occlude()
                .v_flex()
                .min_w(px(180.))
                .py(px(4.))
                .elevation_2(cx)
                .on_mouse_down(
                    MouseButton::Left,
                    |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                    },
                )
                // A press anywhere outside closes it, except on its own
                // button, whose click toggles it.
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if !this.settings_button_hovered && this.show_settings_popover {
                        this.show_settings_popover = false;
                        cx.notify();
                    }
                }))
                .on_mouse_move(|_: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                })
                .child(
                    div().px(px(10.)).py(px(4.)).child(
                        Label::new(t!("graph.display.title"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
                )
                .child(separator())
                .child(
                    display_row("toggle-sha-length", 0, cx)
                        .on_click(|_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            update_graph_display(cx, |display| {
                                display.sha_length = match display.sha_length {
                                    0 => 8,
                                    8 => 10,
                                    10 => 12,
                                    12 => 40,
                                    _ => 0,
                                };
                            });
                        })
                        .child(
                            Icon::new(IconName::GitCommit)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(Label::new(t!("graph.display.sha_length")).size(LabelSize::XSmall))
                        .child(div().flex_1())
                        .child(
                            Label::new(sha_length_label)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .child(display_toggle(
                    "toggle-subject-col",
                    t!("graph.display.subject_column"),
                    show_subject_column,
                    0,
                    |cx| {
                        cx.update_global::<SettingsState, _>(|state, _cx| {
                            state.settings_mut().show_subject_column =
                                !state.settings().show_subject_column;
                            if let Err(error) = state.save() {
                                log::warn!("Failed to save settings: {error}");
                            }
                        });
                    },
                    cx,
                ))
                .child(display_toggle(
                    "toggle-author-col",
                    t!("graph.display.author_column"),
                    display.author_column,
                    0,
                    |cx| update_graph_display(cx, |display| display.author_column ^= true),
                    cx,
                ))
                .child(display_toggle(
                    "toggle-author-email",
                    t!("graph.display.author_email"),
                    display.author_email,
                    1,
                    |cx| update_graph_display(cx, |display| display.author_email ^= true),
                    cx,
                ))
                .child(display_toggle(
                    "toggle-date-col",
                    t!("graph.display.date_column"),
                    display.date_column,
                    0,
                    |cx| update_graph_display(cx, |display| display.date_column ^= true),
                    cx,
                ))
                .child(display_toggle(
                    "toggle-absolute-dates",
                    t!("graph.display.absolute_dates"),
                    display.absolute_dates,
                    1,
                    |cx| update_graph_display(cx, |display| display.absolute_dates ^= true),
                    cx,
                ))
                .child(display_toggle(
                    "toggle-avatars",
                    t!("graph.display.avatars"),
                    display.avatars,
                    0,
                    |cx| update_graph_display(cx, |display| display.avatars ^= true),
                    cx,
                ))
                .children(
                    [
                        (
                            GraphNodeStyle::Avatars,
                            "node-style-avatars",
                            t!("graph.display.node_style.avatars"),
                        ),
                        (
                            GraphNodeStyle::Dots,
                            "node-style-dots",
                            t!("graph.display.node_style.dots"),
                        ),
                    ]
                    .into_iter()
                    .map(|(style, id, label)| {
                        let selected = node_style == style;
                        display_row(id, 1, cx)
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                set_graph_node_style(style, cx);
                            })
                            .child(div().flex_none().size(px(14.)).when(selected, |slot| {
                                slot.child(
                                    Icon::new(IconName::Check)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                            }))
                            .child(
                                Label::new(label)
                                    .size(LabelSize::XSmall)
                                    .color(if selected {
                                        Color::Default
                                    } else {
                                        Color::Muted
                                    }),
                            )
                    }),
                )
                .child(separator())
                .child(display_toggle(
                    "toggle-graph-lanes",
                    t!("graph.display.lanes"),
                    display.lanes,
                    0,
                    |cx| update_graph_display(cx, |display| display.lanes ^= true),
                    cx,
                ))
                .child(display_toggle(
                    "toggle-ref-badges",
                    t!("graph.display.badges"),
                    display.ref_badges,
                    0,
                    |cx| update_graph_display(cx, |display| display.ref_badges ^= true),
                    cx,
                ));

            container =
                container.child(div().absolute().right(px(8.)).top(header_h + px(2.)).child(
                    popover.enter_from_with(
                        "graph-settings-popover-entrance",
                        EnterFrom::Above,
                        MotionDuration::Fast,
                    ),
                ));
        }

        container.into_any_element()
    }
}

/// Group every commit row is in, for what shows only on the row under the
/// pointer.
const COMMIT_ROW_GROUP: &str = "graph-commit-row";

/// The start of a hash, for naming a commit that is not loaded.
fn short_hash(oid: git2::Oid) -> String {
    oid.to_string()[..7].to_owned()
}

/// A header cell over the author or date column, with the handle that resizes
/// the column in the gap before it. The last column's cell also holds the
/// header's buttons.
fn meta_column_header(
    label: SharedString,
    width: f32,
    resize: gpui::Stateful<gpui::Div>,
    buttons: Option<gpui::Div>,
) -> gpui::Div {
    div()
        .relative()
        .w(px(width))
        .ml(px(COLUMN_GAP))
        .pl(px(4.))
        .flex_shrink_0()
        .h_full()
        .h_flex()
        .child(
            div().flex_1().min_w_0().child(
                Label::new(label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            ),
        )
        .children(buttons)
        .child(
            resize
                .left(px(-COLUMN_GAP / 2.0 - 4.0))
                .tooltip(Tooltip::text(t!("graph.column.resize_hint"))),
        )
}

/// The last row of the list, which loads the next page of history. A row of the
/// list's own height and style: it reads as "the list continues". While a page
/// loads it says so in place and stops taking clicks.
fn load_more_row(
    loading: bool,
    row_height: f32,
    hover_bg: gpui::Hsla,
    active_bg: gpui::Hsla,
    view: WeakEntity<GraphView>,
) -> gpui::AnyElement {
    let row = div()
        .id("load-more-row")
        .h_flex()
        .w_full()
        .h(px(row_height))
        .justify_center()
        .gap_1();
    if loading {
        return row
            .child(
                Spinner::new()
                    .size(SpinnerSize::Small)
                    .label(t!("graph.loading_more")),
            )
            .into_any_element();
    }
    row.cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            view.update(cx, |_this, cx| {
                cx.emit(GraphViewEvent::LoadMoreCommits);
            })
            .ok();
        })
        .child(
            Icon::new(IconName::ChevronDown)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            Label::new(t!("graph.load_more"))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .into_any_element()
}

/// Changes and saves what the graph shows. Every graph re-renders from it.
fn update_graph_display(cx: &mut App, change: impl FnOnce(&mut GraphDisplaySettings)) {
    cx.update_global::<SettingsState, _>(|state, _| {
        change(&mut state.settings_mut().graph_display);
        if let Err(error) = state.save() {
            log::warn!("Failed to save the graph display settings: {error}");
        }
    });
}

/// One row of the Display Settings menu, `indent` levels in.
fn display_row(id: &'static str, indent: usize, cx: &App) -> gpui::Stateful<gpui::Div> {
    let hover_bg = cx.colors().ghost_element_hover;
    let active_bg = cx.colors().ghost_element_active;
    div()
        .id(id)
        .h_flex()
        .w_full()
        .h(rems_from_px(28.))
        .pl(px(10. + 16. * indent as f32))
        .pr(px(10.))
        .gap(px(8.))
        .cursor(CursorStyle::PointingHand)
        .rounded_small()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
}

/// A row of the Display Settings menu that turns one thing on or off.
fn display_toggle(
    id: &'static str,
    label: SharedString,
    checked: bool,
    indent: usize,
    toggle: impl Fn(&mut App) + 'static,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let state = if checked {
        CheckState::Checked
    } else {
        CheckState::Unchecked
    };
    display_row(id, indent, cx)
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| toggle(cx))
        .child(Checkbox::new((id, 0usize), state))
        .child(Label::new(label).size(LabelSize::XSmall))
}

/// The note on a pending-changes row whose commit is not loaded, saying why the
/// row hangs from nothing, and the way there: a click loads history down to it.
fn unloaded_head_note(
    list_index: usize,
    head: &UnloadedHead,
    view: WeakEntity<GraphView>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let mut note = div()
        .id(ElementId::NamedInteger(
            "unloaded-head".into(),
            list_index as u64,
        ))
        .min_w_0()
        .overflow_x_hidden()
        .h_flex()
        .gap(px(2.))
        .px(px(4.))
        .rounded_small()
        .child(
            Label::new(t!("graph.working_tree.head_not_loaded"))
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate(),
        );
    // The hash and the stub already say the commit is elsewhere, so in a
    // narrow panel the note gives way before the row's title does.
    note.style().flex_shrink = Some(UNLOADED_NOTE_SHRINK);
    let oid = head.oid;
    let hover_bg = cx.colors().ghost_element_hover;
    let active_bg = cx.colors().ghost_element_active;
    note.cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .tooltip(Tooltip::text(t!(
            "graph.working_tree.load_head",
            hash = head.short_id.clone()
        )))
        .child(
            Icon::new(IconName::ChevronDown)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            // The row's own click selects the worktree; this goes to its commit.
            cx.stop_propagation();
            view.update(cx, |this, cx| this.reveal_worktree_head(oid, cx))
                .ok();
        })
}

#[derive(Clone)]
struct WorkingTreeRowParams {
    list_index: usize,
    selected: bool,
    staged_count: usize,
    unstaged_count: usize,
    combined_breakdown: HashMap<FileChangeKind, usize>,
    worktree_name: String,
    branch_name: Option<String>,
    head_detached: bool,
    is_current_worktree: bool,
    is_orphan_worktree: bool,
    pass_through_edges: Vec<GraphEdge>,
    row_height: f32,
    graph_col_width: f32,
    hash_col_width: f32,
    /// Whether lanes run past the graph column's right edge.
    graph_clipped: bool,
    working_tree_bg: gpui::Hsla,
    working_tree_border_color: gpui::Hsla,
    node_color: gpui::Hsla,
    selected_bg: gpui::Hsla,
    hover_bg: gpui::Hsla,
    active_bg: gpui::Hsla,
    panel_bg: gpui::Hsla,
    selected_border: gpui::Hsla,
    view: WeakEntity<GraphView>,
    /// Width of the commit rows' author and date columns, with their gaps.
    meta_width: f32,
    show_graph_lanes: bool,
    /// Whether commits are drawn as avatars, which the pending node then
    /// matches in size.
    avatar_on_node: bool,
    compact_mul: f32,
    has_context_menu: bool,
    graph_style: GraphStyle,
    /// Lane occupied by the pending-changes pseudo-node.
    node_lane: usize,
    /// Lane occupied by the visible HEAD commit this pseudo-node descends from.
    parent_lane: Option<usize>,
    /// Set when the worktree is on a commit the graph has not loaded.
    unloaded_head: Option<UnloadedHead>,
}

/// Render the virtual "Working Tree" row that appears at the top of the graph.
fn render_working_tree_row(params: WorkingTreeRowParams, cx: &App) -> gpui::AnyElement {
    let WorkingTreeRowParams {
        list_index,
        selected,
        staged_count,
        unstaged_count,
        combined_breakdown,
        worktree_name,
        branch_name,
        head_detached,
        is_current_worktree,
        is_orphan_worktree,
        pass_through_edges,
        row_height,
        graph_col_width,
        hash_col_width,
        graph_clipped,
        working_tree_bg,
        working_tree_border_color,
        node_color,
        selected_bg,
        hover_bg,
        active_bg,
        panel_bg,
        selected_border,
        view,
        meta_width,
        show_graph_lanes,
        avatar_on_node,
        compact_mul,
        has_context_menu,
        graph_style,
        node_lane,
        parent_lane,
        unloaded_head,
    } = params;
    let head_unloaded = unloaded_head.is_some();
    let bg = if selected {
        selected_bg
    } else {
        working_tree_bg
    };
    let row_hover_bg = if selected { selected_bg } else { hover_bg };
    let row_active_bg = if selected { selected_bg } else { active_bg };
    let left_tab_color = if selected {
        selected_border
    } else {
        working_tree_border_color
    };

    let conflicted_count = combined_breakdown
        .get(&FileChangeKind::Conflicted)
        .copied()
        .unwrap_or(0);

    let graph_width = graph_col_width;
    let (node_x, node_pinned) = node_center_x(node_lane, graph_width);
    // A detached HEAD has no branch to name, but saying so beats saying nothing:
    // the row would otherwise read identically to a worktree whose branch simply
    // failed to load.
    let branch_name = branch_name.filter(|branch| !branch.is_empty());
    // Hanging right from its commit, the row says which branch it is on by where
    // it is; the branch is worth its width only when that commit is elsewhere.
    let anchored = parent_lane.is_some();
    let branch_tooltip = match (&branch_name, head_detached) {
        (Some(branch), _) => t!("graph.pending_on", branch = branch.clone()),
        (None, true) => t!("graph.pending_on_detached"),
        (None, false) => t!("graph.pending_changes"),
    };
    let row_title = match (is_orphan_worktree, branch_name, head_detached) {
        (true, Some(branch), _) => t!("graph.no_commits_on", branch = branch),
        (true, None, true) => t!("graph.no_commits_detached"),
        (true, None, false) => t!("graph.no_commits_yet"),
        (false, _, _) if is_current_worktree || anchored => t!("graph.pending_changes"),
        (false, Some(branch), _) => t!("graph.pending_on", branch = branch),
        (false, None, true) => t!("graph.pending_on_detached"),
        (false, None, false) => t!("graph.pending_changes"),
    };
    // The pencil is inside the node when the node is large enough to hold it.
    let icon_on_node = show_graph_lanes && avatar_on_node;
    let view_click = view.clone();

    div()
        .id(ElementId::NamedInteger(
            "commit-row".into(),
            list_index as u64,
        ))
        .h_flex()
        .items_center()
        .h(px(row_height))
        .w_full()
        .pr(px(ROW_PADDING_RIGHT))
        .bg(bg)
        .cursor(CursorStyle::PointingHand)
        .when(!has_context_menu, |el| {
            el.hover(move |s| s.bg(row_hover_bg))
        })
        .active(move |s| s.bg(row_active_bg))
        .on_click(
            move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                view_click
                    .update(cx, |this, cx| {
                        this.dismiss_context_menu(cx);
                        this.select_list_index(list_index, cx);
                    })
                    .ok();
            },
        )
        .child(div().w(px(3.)).h_full().flex_shrink_0().bg(left_tab_color))
        .child(div().w(px(5.)).flex_shrink_0())
        // Graph column with canvas (hollow circle node + connecting line down)
        .when(show_graph_lanes, |el| {
            el.child(
                div()
                    .relative()
                    .w(px(graph_width))
                    .flex_shrink_0()
                    .h_full()
                    .child(
                        canvas(
                            |_bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {},
                            move |bounds: Bounds<Pixels>,
                                  _: (),
                                  window: &mut Window,
                                  cx: &mut App| {
                                let lanes = cx.colors().lanes;
                                window.with_content_mask(Some(graph_cell_mask(bounds)), |window| {
                                    let origin = bounds.origin;
                                    let h = bounds.size.height;
                                    let mid_y = px(row_height / 2.0);
                                    let node_x_px = px(node_x);
                                    let cx_x = origin.x + node_x_px;
                                    let cy_y = origin.y + mid_y;

                                    for edge in &pass_through_edges {
                                        let lane_x = lane_center_x(edge.from_lane);
                                        let mut color = lanes[edge.color_index % lanes.len()];
                                        if graph_clipped {
                                            color.a *= clipped_lane_alpha(lane_x, graph_width);
                                        }
                                        paint_vertical_lane(
                                            window,
                                            origin.x + px(lane_x),
                                            origin.y,
                                            origin.y + h,
                                            color,
                                        );
                                    }

                                    // A pending-changes node is a graph tip with one
                                    // explicit parent: the worktree's visible HEAD.
                                    // Orphan rows intentionally have no dangling edge.
                                    if let Some(parent_lane) = parent_lane {
                                        let parent_lane_x = lane_center_x(parent_lane);
                                        let parent_x = origin.x + px(parent_lane_x);
                                        let end_y = origin.y + h;
                                        let background: Background = if graph_clipped {
                                            clipped_line_background(
                                                node_color,
                                                node_x,
                                                parent_lane_x,
                                                graph_width,
                                            )
                                        } else {
                                            node_color.into()
                                        };

                                        if parent_x == cx_x {
                                            paint_vertical_lane(
                                                window, cx_x, cy_y, end_y, background,
                                            );
                                        } else {
                                            paint::paint_lane_change(
                                                window,
                                                graph_style,
                                                LaneChange::OutOfNode,
                                                point(cx_x, cy_y),
                                                point(parent_x, end_y),
                                                px(GRAPH_EDGE_STROKE),
                                                background,
                                            );
                                        }
                                    }

                                    let center = point(cx_x, cy_y);
                                    // Drawn open, where a commit is solid: these
                                    // changes are not one yet. The lines are cleared
                                    // only as far as the ring, so that they meet it.
                                    let outer = pending_node_radius(avatar_on_node, compact_mul);
                                    clear_node(window, center, px(outer), panel_bg, bg);
                                    paint::paint_ring(
                                        window,
                                        center,
                                        px(outer - PENDING_RING_STROKE / 2.0),
                                        px(PENDING_RING_STROKE),
                                        node_color.opacity(0.8),
                                        BorderStyle::Dashed,
                                    );
                                    if !avatar_on_node {
                                        paint::paint_ring(
                                            window,
                                            center,
                                            px(4.0 * compact_mul),
                                            px(2.0),
                                            node_color,
                                            BorderStyle::Solid,
                                        );
                                    }

                                    // The commit this worktree is on is further down
                                    // than the loaded history. A stub that fades out
                                    // inside the row says the line goes on, without
                                    // pointing at a commit that is not its parent. It
                                    // starts under the rings: the disc that clears the
                                    // lines behind a node would cover all but its end.
                                    if head_unloaded {
                                        let visible = if graph_clipped {
                                            clipped_lane_alpha(node_x, graph_width)
                                        } else {
                                            1.0
                                        };
                                        let top = cy_y + px(outer);
                                        paint_vertical_lane(
                                            window,
                                            cx_x,
                                            top,
                                            origin.y + h,
                                            linear_gradient(
                                                180.0,
                                                linear_color_stop(
                                                    node_color.opacity(
                                                        UNLOADED_HEAD_STUB_ALPHA * visible,
                                                    ),
                                                    0.0,
                                                ),
                                                linear_color_stop(
                                                    node_color.opacity(
                                                        UNLOADED_HEAD_STUB_END_ALPHA * visible,
                                                    ),
                                                    1.0,
                                                ),
                                            ),
                                        );
                                    }

                                    if node_pinned {
                                        paint_pinned_marker(window, point(cx_x, cy_y), node_color);
                                    }
                                });
                            },
                        )
                        .size_full(),
                    )
                    .when(icon_on_node, |cell| {
                        let size = 2.0 * pending_node_radius(true, compact_mul);
                        cell.child(
                            div()
                                .absolute()
                                .left(px(node_x - size / 2.0))
                                .top(px((row_height - size) / 2.0))
                                .size(px(size))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(IconName::Edit)
                                        .size(IconSize::Custom(gpui::rems(
                                            PENDING_ICON_SIZE * compact_mul / BASE_REM,
                                        )))
                                        .color(Color::Custom(node_color)),
                                ),
                        )
                    }),
            )
        })
        .child(div().w(px(GRIP_WIDTH)).flex_shrink_0())
        .child(
            div()
                .w(px(hash_col_width))
                .flex_shrink_0()
                .h_flex()
                .items_center()
                .gap(px(4.))
                .when(!icon_on_node, |cell| {
                    cell.child(
                        Icon::new(IconName::Edit)
                            .size(IconSize::XSmall)
                            .color(Color::Custom(node_color)),
                    )
                })
                // The row cannot point at its commit, so it names it, in the
                // style the commit rows give their own hashes.
                .children(unloaded_head.as_ref().map(|head| {
                    div().min_w_0().code_font_family(cx).child(
                        Label::new(head.short_id.clone())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .weight(gpui::FontWeight::MEDIUM)
                            .truncate(),
                    )
                })),
        )
        .child({
            let mut message_col = div()
                .flex_1()
                .min_w_0()
                .h_flex()
                .items_center()
                .gap(px(6.))
                .overflow_x_hidden();

            // The current worktree is the repository the tab is named after, so
            // its name is only worth a chip on another worktree's row.
            if !is_current_worktree {
                message_col = message_col.child(worktree_chip(
                    ElementId::NamedInteger("graph-worktree-chip".into(), list_index as u64),
                    worktree_name,
                    branch_tooltip,
                    node_color,
                ));
            }
            if is_orphan_worktree {
                message_col = message_col.child(
                    div()
                        .flex_shrink_0()
                        .child(Badge::new(t!("graph.new_branch")).color(Color::Warning)),
                );
            }

            message_col = message_col.child(
                div().min_w_0().child(
                    Label::new(row_title)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            );

            // The counts once, as quiet text: the sidebar lists the files and
            // the status bar repeats the totals.
            let counts = [
                (
                    staged_count,
                    t!("graph.working_tree.staged", count = staged_count),
                ),
                (
                    unstaged_count,
                    t!("graph.working_tree.unstaged", count = unstaged_count),
                ),
            ];
            for (index, (_, text)) in counts
                .into_iter()
                .filter(|(count, _)| *count > 0)
                .enumerate()
            {
                if index > 0 {
                    message_col = message_col.child(
                        Label::new(SharedString::new_static("·"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    );
                }
                message_col = message_col.child(
                    div()
                        .flex_shrink_0()
                        .child(Label::new(text).size(LabelSize::XSmall).color(Color::Muted)),
                );
            }
            // A conflict blocks committing, so it keeps a colour.
            if conflicted_count > 0 {
                message_col = message_col.child(
                    div().flex_shrink_0().child(
                        Label::new(t!(
                            "graph.working_tree.conflicted",
                            count = conflicted_count
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                    ),
                );
            }
            if let Some(head) = &unloaded_head {
                message_col =
                    message_col.child(unloaded_head_note(list_index, head, view.clone(), cx));
            }

            message_col
        })
        // As wide as the commit rows' author and date columns, so the message
        // column ends where theirs does.
        .child(div().w(px(meta_width)).flex_shrink_0())
        .into_any_element()
}

/// Colours of the initials an author avatar shows while it has no image.
#[derive(Clone, Copy)]
struct AvatarFallback {
    background: gpui::Hsla,
    text: gpui::Hsla,
}

/// Diameter of the avatar before the author's name, at scale 1.
const AUTHOR_AVATAR_SIZE: f32 = 16.0;

/// Where the author's avatar goes, as `(on the node, before the author's
/// name)`, for the chosen node style and the Display Settings toggles.
///
/// The avatar appears once at most. On the node needs the lanes to be shown;
/// with them hidden it falls back to the author column, the only place left
/// that shows who wrote the commit.
fn avatar_placement(
    style: GraphNodeStyle,
    show_avatars: bool,
    show_graph_lanes: bool,
) -> (bool, bool) {
    if !show_avatars {
        return (false, false);
    }
    match style {
        GraphNodeStyle::Avatars if show_graph_lanes => (true, false),
        GraphNodeStyle::Avatars | GraphNodeStyle::Dots => (false, true),
    }
}

/// Saves the graph's node style. Every graph view re-renders from the setting,
/// and the Settings window's page follows it.
fn set_graph_node_style(style: GraphNodeStyle, cx: &mut App) {
    cx.update_global::<SettingsState, _>(|state, _| {
        if state.settings().graph_node_style == style {
            return;
        }
        state.settings_mut().graph_node_style = style;
        if let Err(error) = state.save() {
            log::warn!("Failed to save the graph node style: {error}");
        }
    });
}

/// An author's avatar `diameter` pixels across: the resolved image, or their
/// initials on a quiet disc while there is none.
///
/// One fallback style everywhere it appears, on the node or before the
/// author's name, so a commit by someone without an avatar reads as "no
/// picture" rather than as a different kind of node.
fn render_author_avatar(
    avatar_url: Option<String>,
    initials: SharedString,
    fallback: AvatarFallback,
    diameter: f32,
) -> gpui::Div {
    let size = px(diameter);
    let initials_size = px(diameter * 7.0 / 16.0);
    let fallback_disc = move |initials: SharedString| {
        div()
            .size_full()
            .rounded_full()
            .bg(fallback.background)
            .flex()
            .items_center()
            .justify_center()
            .text_size(initials_size)
            .text_color(fallback.text)
            .child(initials)
    };
    let container = div()
        .flex_none()
        .size(size)
        .rounded_full()
        .overflow_hidden();
    match avatar_url {
        Some(url) => container.child(
            img(url)
                .rounded_full()
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || fallback_disc(initials.clone()).into_any_element()),
        ),
        None => container.child(fallback_disc(initials)),
    }
}

/// Compute a breakdown of file change kinds from a list of `FileStatus` entries.
pub fn compute_breakdown(files: &[rgitui_git::FileStatus]) -> HashMap<FileChangeKind, usize> {
    let mut map = HashMap::new();
    for f in files {
        *map.entry(f.kind).or_insert(0) += 1;
    }
    map
}

/// The date column's absolute form, in the user's time zone: the month and day,
/// with the year added once the commit is from another year.
fn format_short_date(
    time: &chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    use chrono::Datelike;
    let local = time.with_timezone(&chrono::Local);
    if local.year() == now.with_timezone(&chrono::Local).year() {
        local.format("%b %-d").to_string()
    } else {
        local.format("%b %-d, %Y").to_string()
    }
}

/// The full date and time a date cell's tooltip shows, in the user's time zone.
fn format_full_date(time: &chrono::DateTime<chrono::Utc>) -> String {
    time.with_timezone(&chrono::Local)
        .format("%a %b %-d %Y, %H:%M")
        .to_string()
}

/// How long ago something happened, at the granularity the date column shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Age {
    JustNow,
    Minutes(i64),
    Hours(i64),
    Days(i64),
    Weeks(i64),
    Months(i64),
    Years(i64),
}

impl Age {
    fn between(time: &chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> Self {
        let duration = now.signed_duration_since(*time);
        if duration.num_minutes() < 1 {
            Age::JustNow
        } else if duration.num_minutes() < 60 {
            Age::Minutes(duration.num_minutes())
        } else if duration.num_hours() < 24 {
            Age::Hours(duration.num_hours())
        } else if duration.num_days() < 7 {
            Age::Days(duration.num_days())
        } else if duration.num_weeks() < 4 {
            Age::Weeks(duration.num_weeks())
        } else if duration.num_days() < 365 {
            Age::Months(duration.num_days() / 30)
        } else {
            Age::Years(duration.num_days() / 365)
        }
    }

    fn label(self) -> SharedString {
        match self {
            Age::JustNow => t!("time.just_now"),
            Age::Minutes(count) => t!("time.minutes_short", count = count),
            Age::Hours(count) => t!("time.hours_short", count = count),
            Age::Days(count) => t!("time.days_short", count = count),
            Age::Weeks(count) => t!("time.weeks_short", count = count),
            Age::Months(count) => t!("time.months_short", count = count),
            Age::Years(count) => t!("time.years_short", count = count),
        }
    }
}

/// Date column labels for one render.
///
/// The rows on screen mostly share a handful of labels ("3d", "2mo"), so each
/// is formatted once per render rather than once per row. They are rebuilt
/// every render, so they keep up with the clock and the language.
#[derive(Default)]
struct DateLabels {
    relative: HashMap<Age, SharedString>,
    absolute: HashMap<chrono::NaiveDate, SharedString>,
}

impl DateLabels {
    fn label(
        &mut self,
        time: &chrono::DateTime<chrono::Utc>,
        now: chrono::DateTime<chrono::Utc>,
        absolute: bool,
    ) -> SharedString {
        if absolute {
            let day = time.with_timezone(&chrono::Local).date_naive();
            self.absolute
                .entry(day)
                .or_insert_with(|| format_short_date(time, now).into())
                .clone()
        } else {
            self.relative
                .entry(Age::between(time, now))
                .or_insert_with_key(|age| age.label())
                .clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use rgitui_git::{CommitInfo, FileChangeKind, FileStatus, RefLabel, Signature};
    use rgitui_test_support::ViewTest;
    use std::path::PathBuf;

    fn make_oid(byte: u8) -> git2::Oid {
        let mut bytes = [0_u8; 20];
        bytes[0] = byte;
        git2::Oid::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn the_author_kind_filter_cycles_and_sorts_commits_by_agent() {
        assert_eq!(AuthorKindFilter::All.next(), AuthorKindFilter::Agents);
        assert_eq!(AuthorKindFilter::Agents.next(), AuthorKindFilter::Humans);
        assert_eq!(AuthorKindFilter::Humans.next(), AuthorKindFilter::All);

        let mut agent = make_commit(1, &[2], Vec::new());
        agent.co_authors = vec![Signature {
            name: "Claude".into(),
            email: "noreply@anthropic.com".into(),
        }];
        let human = make_commit(2, &[], Vec::new());
        let commits = Arc::new(vec![agent, human]);

        let (all, text) = filter_by_author_kind(&commits, AuthorKindFilter::All, &[]);
        assert!(
            Arc::ptr_eq(&all, &commits),
            "nothing filtered, nothing copied"
        );
        assert_eq!(text[0].agent.as_deref(), Some("Claude"));
        assert_eq!(text[1].agent, None);

        let (agents, text) = filter_by_author_kind(&commits, AuthorKindFilter::Agents, &[]);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].oid, make_oid(1));
        assert_eq!(text.len(), 1);

        let (humans, _) = filter_by_author_kind(&commits, AuthorKindFilter::Humans, &[]);
        assert_eq!(humans.len(), 1);
        assert_eq!(humans[0].oid, make_oid(2));
    }

    #[test]
    fn the_hash_column_fits_the_chosen_length() {
        assert_eq!(hash_column_width(0), SHORT_HASH_COLUMN_WIDTH);
        assert_eq!(hash_column_width(8), SHORT_HASH_COLUMN_WIDTH);
        let full = hash_column_width(40);
        assert!(
            full >= 40.0 * 12.0 * 0.6,
            "a full SHA is not cut off: {full}"
        );
        assert!(hash_column_width(12) < full);
    }

    fn make_commit(oid: u8, parents: &[u8], refs: Vec<RefLabel>) -> CommitInfo {
        CommitInfo {
            oid: make_oid(oid),
            short_id: format!("{oid:07x}"),
            summary: format!("Commit {oid}"),
            message: format!("Commit {oid}"),
            author: Signature {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            committer: Signature {
                name: "Test".to_string(),
                email: "test@example.com".to_string(),
            },
            co_authors: Vec::new(),
            time: Utc::now(),
            parent_oids: parents.iter().map(|parent| make_oid(*parent)).collect(),
            refs,
            is_signed: false,
        }
    }

    fn checkout(path: &str, head: u8) -> Checkout {
        Checkout {
            path: PathBuf::from(path),
            head: Some(make_oid(head)),
        }
    }

    #[test]
    fn the_first_look_at_a_checkout_selects_something_unless_the_user_has() {
        let now = checkout("repo", 1);
        assert_eq!(
            follow_step(None, &now, None, true),
            Some(Follow::PendingOrHead)
        );
        assert_eq!(follow_step(None, &now, Some(make_oid(9)), false), None);
    }

    #[test]
    fn the_selection_follows_head_only_from_head() {
        let (before, after) = (checkout("repo", 1), checkout("repo", 2));
        let step = |selected: Option<u8>, idle| {
            follow_step(Some(&before), &after, selected.map(make_oid), idle)
        };
        assert_eq!(step(Some(1), false), Some(Follow::Head));
        assert_eq!(step(None, true), Some(Follow::Head));
        assert_eq!(step(Some(9), false), None, "another commit stays selected");
        assert_eq!(step(None, false), None, "and so do the pending changes");
        // Neither a refresh nor a look at another worktree moves it.
        assert_eq!(follow_step(Some(&before), &before, None, true), None);
        let elsewhere = checkout("worktree", 2);
        assert_eq!(
            follow_step(Some(&before), &elsewhere, Some(make_oid(1)), false),
            None
        );
    }

    fn open_graph() -> ViewTest<GraphView> {
        ViewTest::open(|_, cx: &mut Context<GraphView>| {
            rgitui_settings::init_test(cx);
            GraphView::new(cx)
        })
    }

    /// Lays `commits` out and tells the graph what the checkout is.
    fn refresh(
        view: &mut ViewTest<GraphView>,
        commits: &[CommitInfo],
        dirty: bool,
        head: git2::Oid,
    ) {
        let mut info = dirty_worktree("repo", Some(head), true);
        info.unstaged_count = usize::from(dirty);
        view.update(|graph, _, cx| {
            graph.set_commits(Arc::new(commits.to_vec()), cx);
            graph.set_worktree_statuses(vec![info], cx);
            graph.follow_checkout(Path::new("repo"), Some(head), cx);
        });
        view.app().run_until_parked();
    }

    fn cursor(view: &ViewTest<GraphView>) -> (Option<PathBuf>, Option<git2::Oid>) {
        view.read(|graph, _| (graph.selected_worktree(), graph.selected_oid))
    }

    #[test]
    fn the_cursor_goes_from_the_pending_changes_to_the_commit_made_of_them() {
        let mut view = open_graph();
        let old = make_commit(1, &[], vec![]);
        refresh(&mut view, std::slice::from_ref(&old), true, old.oid);
        assert_eq!(cursor(&view), (Some(PathBuf::from("repo")), None));

        let new = make_commit(2, &[1], vec![]);
        refresh(&mut view, &[new.clone(), old.clone()], false, new.oid);
        assert_eq!(cursor(&view), (None, Some(new.oid)));

        // Amended: the commit selected is gone, and its successor takes over.
        let amended = make_commit(3, &[1], vec![]);
        refresh(
            &mut view,
            &[amended.clone(), old.clone()],
            false,
            amended.oid,
        );
        assert_eq!(cursor(&view), (None, Some(amended.oid)));

        // A row appearing above it moves the row, not the selection.
        refresh(&mut view, &[amended.clone(), old], true, amended.oid);
        assert_eq!(cursor(&view), (None, Some(amended.oid)));
        view.read(|graph, _| assert_eq!(graph.selected_index(), Some(1)));

        view.update(|graph, _, cx| graph.mark_worktree_selected(Path::new("repo"), cx));
        assert_eq!(cursor(&view), (Some(PathBuf::from("repo")), None));
    }

    fn pending(oid: u8) -> PendingScroll {
        PendingScroll {
            oid: make_oid(oid),
            show_worktree_rows: false,
        }
    }

    #[test]
    fn a_loaded_pending_commit_is_revealed_even_while_more_history_remains() {
        let commits = vec![
            make_commit(3, &[2], Vec::new()),
            make_commit(2, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ];
        for all_loaded in [false, true] {
            assert_eq!(
                pending_scroll_step(pending(2), &commits, all_loaded),
                PendingScrollStep::Reveal(1),
            );
        }
    }

    /// A commit a few pages back used to get one page loaded for it and then
    /// nothing, so "Show in Graph" did nothing for it.
    #[test]
    fn a_pending_commit_keeps_history_paging_until_it_arrives_or_history_ends() {
        let commits = vec![make_commit(2, &[1], Vec::new())];
        assert_eq!(
            pending_scroll_step(pending(9), &commits, false),
            PendingScrollStep::LoadMore
        );
        assert_eq!(
            pending_scroll_step(pending(9), &commits, true),
            PendingScrollStep::Abandon
        );
    }

    fn linear_history(newest: u8, oldest: u8) -> Vec<CommitInfo> {
        (oldest..=newest)
            .rev()
            .map(|oid| {
                let parent = [oid - 1];
                make_commit(oid, if oid > 1 { &parent } else { &[] }, Vec::new())
            })
            .collect()
    }

    /// Lays `commits` out as one page of a longer history.
    fn load_page(view: &mut ViewTest<GraphView>, commits: Vec<CommitInfo>, all_loaded: bool) {
        view.update(|graph, _, cx| {
            graph.set_commits(Arc::new(commits), cx);
            graph.set_all_loaded(all_loaded, cx);
        });
        view.app().run_until_parked();
    }

    #[test]
    fn a_commit_further_back_is_selected_once_history_reaches_it() {
        let mut view = open_graph();
        load_page(&mut view, linear_history(9, 7), false);
        view.update(|graph, _, cx| graph.scroll_to_commit(make_oid(2), cx));
        assert_eq!(cursor(&view).1, None);

        load_page(&mut view, linear_history(9, 5), false);
        view.read(|graph, _| assert!(graph.pending_scroll.is_some(), "still paging"));
        load_page(&mut view, linear_history(9, 1), true);
        assert_eq!(cursor(&view).1, Some(make_oid(2)));
        view.read(|graph, _| assert!(graph.pending_scroll.is_none()));
    }

    #[test]
    fn a_reveal_ends_when_the_user_selects_or_history_runs_out() {
        let mut view = open_graph();
        load_page(&mut view, linear_history(9, 7), false);
        view.update(|graph, _, cx| {
            graph.scroll_to_commit(make_oid(2), cx);
            graph.select_list_index(1, cx);
        });
        load_page(&mut view, linear_history(9, 1), false);
        assert_eq!(cursor(&view).1, Some(make_oid(8)), "not pulled away");

        view.update(|graph, _, cx| graph.scroll_to_commit(make_oid(200), cx));
        view.read(|graph, _| assert!(graph.pending_scroll.is_some()));
        view.update(|graph, _, cx| graph.set_all_loaded(true, cx));
        view.read(|graph, _| assert!(graph.pending_scroll.is_none()));
    }

    /// The menu was kept by row, so a commit arriving while it was open turned
    /// "Reset to here" on one commit into a reset to its child.
    #[test]
    fn an_open_menu_stays_on_its_commit_and_closes_with_it() {
        let mut view = open_graph();
        load_page(&mut view, linear_history(3, 1), true);
        let at = point(px(10.), px(10.));
        view.update(|graph, _, cx| graph.show_context_menu(make_oid(2), at, cx));

        load_page(&mut view, linear_history(4, 1), true);
        view.read(|graph, _| {
            let menu = graph.context_menu.as_ref().expect("still open");
            assert_eq!(menu.oid, make_oid(2));
        });

        let rewritten = vec![make_commit(7, &[1], vec![]), make_commit(1, &[], vec![])];
        load_page(&mut view, rewritten, true);
        view.read(|graph, _| assert!(graph.context_menu.is_none()));
    }

    #[test]
    fn a_worktree_row_coming_and_going_leaves_the_selection_on_its_commit() {
        let mut view = open_graph();
        load_page(&mut view, linear_history(5, 1), true);
        view.update(|graph, _, cx| graph.scroll_to_commit(make_oid(2), cx));
        view.read(|graph, _| assert_eq!(graph.selected_index(), Some(3)));

        let other = dirty_worktree("agent", Some(make_oid(4)), false);
        view.update(|graph, _, cx| graph.set_worktree_statuses(vec![other], cx));
        assert_eq!(cursor(&view).1, Some(make_oid(2)));
        view.read(|graph, _| assert_eq!(graph.selected_index(), Some(4)));

        view.update(|graph, _, cx| graph.set_worktree_statuses(Vec::new(), cx));
        assert_eq!(cursor(&view).1, Some(make_oid(2)));
        view.read(|graph, _| assert_eq!(graph.selected_index(), Some(3)));
    }

    #[test]
    fn the_page_keys_move_by_what_fits_and_stop_at_the_ends() {
        assert_eq!(page_rows(320.0, 32.0), 9);
        assert_eq!(page_rows(0.0, 32.0), 1);

        let mut view = open_graph();
        load_page(&mut view, linear_history(5, 1), true);
        view.update(|graph, _, cx| {
            for _ in 0..6 {
                graph.select_page_down(cx);
            }
        });
        assert_eq!(cursor(&view).1, Some(make_oid(1)));
        view.update(|graph, _, cx| {
            for _ in 0..6 {
                graph.select_page_up(cx);
            }
        });
        assert_eq!(cursor(&view).1, Some(make_oid(5)));
    }

    #[test]
    fn a_pasted_hash_finds_its_commit() {
        let commits = linear_history(3, 1);
        let full = make_oid(2).to_string();
        assert_eq!(search_commits(&commits, &full[..7]), [1]);
        assert_eq!(search_commits(&commits, &full), [1]);
        assert_eq!(search_commits(&commits, &format!("{full}0")), [0usize; 0]);
        // Too short to be a hash, and the summaries hold no such text.
        assert_eq!(search_commits(&commits, "020"), [0usize; 0]);
    }

    #[test]
    fn matches_are_marked_whatever_their_case_and_never_misplaced() {
        assert_eq!(match_ranges("Fix the fix", "fix"), [0..3, 8..11]);
        assert_eq!(match_ranges("naïve fix, FIX", "fix"), [7..10, 12..15]);
        assert!(match_ranges("Fix", "").is_empty());
        // Lowercasing this capital moves the bytes after it.
        assert!(match_ranges("\u{130} fix", "fix").is_empty());
    }

    #[test]
    fn the_match_the_search_is_on_survives_a_refresh() {
        let mut view = open_graph();
        load_page(&mut view, linear_history(4, 1), true);
        view.update(|graph, _, cx| {
            graph.show_search = true;
            graph
                .search_editor
                .update(cx, |editor, cx| editor.set_text("commit", cx));
            graph.run_search(false, cx);
        });
        view.app().run_until_parked();
        view.update(|graph, _, cx| {
            graph.go_to_match(2, cx);
            assert_eq!(graph.selected_oid, Some(make_oid(2)));
        });

        load_page(&mut view, linear_history(5, 1), true);
        view.read(|graph, _| {
            assert_eq!(graph.filter_matches.len(), 5);
            assert_eq!(graph.current_match, 3, "still on commit 2");
        });
    }

    /// The edge used to be worked out from the pointer's movement and the
    /// width it had just changed, so a drag ran away from the pointer.
    #[test]
    fn a_dragged_column_follows_the_pointer_and_holds_still_with_it() {
        let right = 1000.0;
        let width = dragged_column_width(right, 850.0, 400.0);
        assert_eq!(width, 150.0 - COLUMN_GAP / 2.0);
        assert_eq!(dragged_column_width(right, 850.0, 400.0), width);
        assert_eq!(dragged_column_width(right, 840.0, 400.0), width + 10.0);
        assert_eq!(dragged_column_width(right, 100.0, 400.0), 400.0);
        assert_eq!(
            dragged_column_width(right, 990.0, 400.0),
            MIN_META_COLUMN_WIDTH
        );
        // Even when there is no room to grow, there is a width.
        assert_eq!(
            dragged_column_width(right, 850.0, 10.0),
            MIN_META_COLUMN_WIDTH
        );
    }

    #[test]
    fn a_long_subject_is_offered_in_full_on_hover() {
        assert!(!subject_may_be_cut("Fix the build", 300.0));
        assert!(subject_may_be_cut(&"word ".repeat(30), 300.0));
        assert!(subject_may_be_cut(&"图".repeat(30), 300.0));
    }

    fn dirty_worktree(
        name: &str,
        head_oid: Option<git2::Oid>,
        is_current: bool,
    ) -> WorktreeGraphInfo {
        WorktreeGraphInfo {
            name: name.to_string(),
            is_current,
            head_oid,
            staged_count: 0,
            unstaged_count: 1,
            combined_breakdown: HashMap::new(),
            worktree_path: PathBuf::from(name),
            branch: Some(name.to_string()),
            head_detached: false,
        }
    }

    fn make_file_status(kind: FileChangeKind) -> FileStatus {
        FileStatus {
            path: PathBuf::from("file.txt"),
            kind,
            old_path: None,
            additions: 0,
            deletions: 0,
        }
    }

    /// A linear `main` on top (20 → 19 → 18, HEAD at 19) whose history further
    /// down fans out into four concurrent two-commit side branches off commit 1.
    fn linear_top_wide_bottom() -> Vec<CommitInfo> {
        vec![
            make_commit(20, &[19], vec![RefLabel::LocalBranch("main".into())]),
            make_commit(19, &[18], vec![RefLabel::Head]),
            make_commit(18, &[1], Vec::new()),
            make_commit(30, &[40], vec![RefLabel::LocalBranch("a".into())]),
            make_commit(31, &[41], vec![RefLabel::LocalBranch("b".into())]),
            make_commit(32, &[42], vec![RefLabel::LocalBranch("c".into())]),
            make_commit(33, &[43], vec![RefLabel::LocalBranch("d".into())]),
            make_commit(40, &[1], Vec::new()),
            make_commit(41, &[1], Vec::new()),
            make_commit(42, &[1], Vec::new()),
            make_commit(43, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ]
    }

    #[test]
    fn a_row_counts_the_lanes_its_edges_come_in_from() {
        // The lane merging in on this row was freed before `lane_count` was
        // taken, but the row still paints it.
        let row = GraphRow {
            commit_index: 0,
            node_lane: 0,
            edges: vec![GraphEdge {
                from_lane: 3,
                to_lane: 0,
                color_index: 0,
                is_merge: false,
            }],
            lane_count: 1,
            node_color: 0,
            has_incoming: true,
            is_head: false,
            is_merge: false,
        };
        assert_eq!(row_lane_extent(&row), 4);
    }

    #[test]
    fn lanes_in_view_only_counts_the_rows_on_screen() {
        let commits = linear_top_wide_bottom();
        let graph_rows = compute_graph(&commits);
        let no_virtual_rows = vec![0; graph_rows.len()];

        assert_eq!(lanes_in_view(0..3, &graph_rows, &no_virtual_rows, &[]), 1);
        assert!(lanes_in_view(0..graph_rows.len(), &graph_rows, &no_virtual_rows, &[]) >= 5);
    }

    #[test]
    fn lanes_in_view_counts_a_worktree_rows_lane() {
        let commits = linear_top_wide_bottom();
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![dirty_worktree("main", Some(make_oid(19)), true)];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);
        let worktree_row = positions[0].list_index;
        let mut virtual_rows_prefix = vec![0; graph_rows.len() + 1];
        for prefix in virtual_rows_prefix.iter_mut().skip(worktree_row + 1) {
            *prefix = 1;
        }

        assert_eq!(
            lanes_in_view(
                worktree_row..worktree_row + 1,
                &graph_rows,
                &virtual_rows_prefix,
                &positions
            ),
            positions[0].node_lane + 1
        );
    }

    #[test]
    fn a_worktree_side_lane_sits_beside_its_own_row_not_the_whole_graph() {
        let commits = linear_top_wide_bottom();
        let graph_rows = compute_graph(&commits);
        let widest = graph_rows.iter().map(row_lane_extent).max().unwrap();
        let worktrees = vec![dirty_worktree("main", Some(make_oid(19)), true)];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        // HEAD (19) has a child above it, so its worktree takes a side lane:
        // the first one past the lanes HEAD's row draws.
        assert_eq!(positions[0].node_lane, row_lane_extent(&graph_rows[1]));
        assert_eq!(positions[0].node_lane, 1);
        assert!(positions[0].node_lane < widest);
    }

    #[test]
    fn the_graph_column_keeps_room_for_five_lanes_while_it_can() {
        let reserved = natural_graph_column_width(RESERVED_GRAPH_LANES);
        // One to five lanes on screen draw the same column: a branch coming
        // into view moves nothing.
        for lanes in 1..=RESERVED_GRAPH_LANES {
            assert_eq!(reserved_graph_column_width(lanes, 270.0), reserved);
        }
        assert_eq!(
            reserved_graph_column_width(8, 270.0),
            natural_graph_column_width(8)
        );
        // A cap below the reservation wins, down to the header label.
        assert_eq!(reserved_graph_column_width(1, 100.0), 100.0);
        assert_eq!(reserved_graph_column_width(1, 10.0), MIN_GRAPH_COLUMN_WIDTH);
    }

    #[test]
    fn the_graph_column_fits_its_lanes_within_the_cap() {
        assert_eq!(graph_column_width(1, 270.0), MIN_GRAPH_COLUMN_WIDTH);
        assert_eq!(graph_column_width(5, 270.0), natural_graph_column_width(5));
        assert_eq!(graph_column_width(50, 270.0), 270.0);
        // A cap below the minimum still leaves room for the header label.
        assert_eq!(graph_column_width(50, 10.0), MIN_GRAPH_COLUMN_WIDTH);
    }

    #[test]
    fn a_narrow_panel_drops_the_author_then_the_date_before_the_subject() {
        let author = Some(150.0);
        let date = Some(100.0);
        let graph = 80.0;
        // Room for everything.
        assert_eq!(
            fit_meta_columns(1200.0, graph, true, author, date),
            (true, true)
        );
        // Room for the date but not the author as well.
        let without_author =
            ROW_FIXED_WIDTH + graph + MIN_MESSAGE_COLUMN_WIDTH + COLUMN_GAP + 100.0;
        assert_eq!(
            fit_meta_columns(without_author, graph, true, author, date),
            (false, true)
        );
        // Room for the subject alone.
        assert_eq!(
            fit_meta_columns(500.0, graph, true, author, date),
            (false, false)
        );
        // Columns the user hid stay hidden; nothing changes before layout or
        // when there is no subject column to protect.
        assert_eq!(
            fit_meta_columns(1200.0, graph, true, None, date),
            (false, true)
        );
        assert_eq!(
            fit_meta_columns(0.0, graph, true, author, date),
            (true, true)
        );
        assert_eq!(
            fit_meta_columns(500.0, graph, false, author, date),
            (true, true)
        );
    }

    #[test]
    fn the_graph_leaves_the_message_column_its_minimum() {
        let panel = 1000.0;
        let budget = graph_width_budget(panel, Some(140.0), Some(100.0), true).unwrap();
        let author = COLUMN_GAP + 140.0;
        let date = COLUMN_GAP + 100.0;
        assert_eq!(
            panel - ROW_FIXED_WIDTH - author - date - budget,
            MIN_MESSAGE_COLUMN_WIDTH
        );

        // Hiding columns frees their space for the graph.
        let roomier = graph_width_budget(panel, None, None, true).unwrap();
        assert_eq!(roomier, budget + author + date);
        assert_eq!(
            graph_width_budget(panel, None, None, false).unwrap(),
            roomier + MIN_MESSAGE_COLUMN_WIDTH
        );

        // A narrow panel still gets a usable, if clipped, graph column.
        let cramped = graph_width_budget(400.0, Some(140.0), Some(100.0), true).unwrap();
        assert_eq!(graph_column_width(30, cramped), MIN_GRAPH_COLUMN_WIDTH);

        assert_eq!(
            graph_width_budget(0.0, Some(140.0), Some(100.0), true),
            None
        );
    }

    #[test]
    fn nodes_are_pinned_only_when_their_lane_is_cut_off() {
        for lanes in 1..40 {
            let width = graph_column_width(lanes, MAX_GRAPH_COLUMN_WIDTH);
            for lane in 0..lanes {
                assert_eq!(
                    node_center_x(lane, width),
                    (lane_center_x(lane), false),
                    "lane {lane} of {lanes} fits its natural width"
                );
            }
        }

        let width = graph_column_width(50, 270.0);
        let (x, pinned) = node_center_x(40, width);
        assert!(pinned);
        assert_eq!(x, width - LANE_WIDTH);
    }

    #[test]
    fn clipped_lanes_fade_toward_the_right_edge() {
        let width = 270.0;
        assert_eq!(clipped_lane_alpha(lane_center_x(0), width), 1.0);
        assert_eq!(clipped_lane_alpha(width - GRAPH_FADE_WIDTH, width), 1.0);

        let near = clipped_lane_alpha(width - GRAPH_FADE_WIDTH / 2.0, width);
        let edge = clipped_lane_alpha(width, width);
        assert!(near < 1.0 && edge < near);
        assert_eq!(edge, 0.25);
        assert_eq!(clipped_lane_alpha(width + 100.0, width), 0.25);
    }

    #[test]
    fn an_edge_crossing_the_clipped_edge_fades_across_its_visible_part() {
        let width = 270.0;
        let fade_start = width - GRAPH_FADE_WIDTH;

        // From a visible lane to one past the edge, in either direction: full
        // opacity until the fade, faint where the mask cuts it.
        for (from_x, to_x) in [(30.0, 500.0), (500.0, 30.0)] {
            let [(start, start_alpha), (end, end_alpha)] = clipped_line_stops(from_x, to_x, width);
            assert_eq!(start_alpha, 1.0);
            assert_eq!(end_alpha, 0.25);
            assert_eq!(start, (fade_start - 30.0) / (width - 30.0));
            assert_eq!(end, 1.0);
        }

        // Starting inside the fade, it picks up at the opacity found there.
        let inside = fade_start + GRAPH_FADE_WIDTH / 2.0;
        let [(start, start_alpha), (end, end_alpha)] = clipped_line_stops(inside, 500.0, width);
        assert_eq!(start, 0.0);
        assert_eq!(start_alpha, clipped_lane_alpha(inside, width));
        assert_eq!(end, 1.0);
        assert_eq!(end_alpha, 0.25);
    }

    #[test]
    fn an_edge_short_of_the_fade_or_straight_has_one_opacity() {
        let width = 270.0;

        let [(_, start_alpha), (_, end_alpha)] = clipped_line_stops(30.0, 100.0, width);
        assert_eq!((start_alpha, end_alpha), (1.0, 1.0));

        let straight = width - GRAPH_FADE_WIDTH / 2.0;
        let [(_, start_alpha), (_, end_alpha)] = clipped_line_stops(straight, straight, width);
        assert_eq!(start_alpha, end_alpha);
        assert_eq!(start_alpha, clipped_lane_alpha(straight, width));

        // Wholly past the edge: masked away, but it must not divide by zero or
        // ask for an inverted range.
        let [(_, start_alpha), (_, end_alpha)] = clipped_line_stops(400.0, 500.0, width);
        assert_eq!((start_alpha, end_alpha), (0.25, 0.25));
    }

    #[test]
    fn a_line_only_gets_a_gradient_when_its_opacity_changes() {
        let color = gpui::red();
        let width = 270.0;
        assert!(clipped_line_background(color, 30.0, 100.0, width)
            .as_solid()
            .is_some());
        assert!(clipped_line_background(color, 30.0, 500.0, width)
            .as_solid()
            .is_none());
    }

    #[test]
    fn only_edges_wholly_past_the_column_are_dropped() {
        let edge = |from_lane, to_lane| GraphEdge {
            from_lane,
            to_lane,
            color_index: 0,
            is_merge: false,
        };
        let width = graph_column_width(50, 270.0);
        let last_inside = (0..50)
            .take_while(|&lane| lane_center_x(lane) < width)
            .last()
            .unwrap();

        assert!(edge_reaches_column(&edge(last_inside, last_inside), width));
        assert!(!edge_reaches_column(
            &edge(last_inside + 1, last_inside + 1),
            width
        ));
        // Crossing the edge in either direction still shows its inside part.
        assert!(edge_reaches_column(&edge(0, 40), width));
        assert!(edge_reaches_column(&edge(40, 0), width));
    }

    #[test]
    fn dirty_worktree_beside_real_child_uses_sibling_lane() {
        // 3 -> 2 -> 1, with pending worktree changes also based on 1.
        // The pseudo-node and commit 2 are siblings, so the pseudo-node must
        // not be inserted inline on commit 2's incoming lane.
        let commits = vec![
            make_commit(3, &[2], vec![RefLabel::Head]),
            make_commit(2, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![dirty_worktree("lint-cleanup", Some(make_oid(1)), false)];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        let position = &positions[0];
        assert_eq!(position.commit_index, Some(2));
        assert_eq!(position.list_index, 2);
        assert_eq!(position.parent_lane, Some(graph_rows[2].node_lane));
        assert_ne!(position.node_lane, graph_rows[2].node_lane);

        let pass_through = worktree_pass_through_edges(position, &graph_rows);
        assert!(pass_through.iter().any(|edge| {
            edge.from_lane == graph_rows[2].node_lane && edge.to_lane == graph_rows[2].node_lane
        }));
        assert!(worktree_targets_commit_immediately_above(&positions, 3, 2));
    }

    #[test]
    fn dirty_worktree_at_branch_tip_reuses_tip_lane() {
        let commits = vec![make_commit(1, &[], vec![RefLabel::Head])];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![dirty_worktree("feature", Some(make_oid(1)), true)];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        assert_eq!(positions[0].node_lane, graph_rows[0].node_lane);
        assert_eq!(positions[0].parent_lane, Some(graph_rows[0].node_lane));
        assert!(worktree_pass_through_edges(&positions[0], &graph_rows).is_empty());
    }

    #[test]
    fn worktrees_sharing_a_head_are_siblings_not_a_chain() {
        let commits = vec![make_commit(1, &[], vec![RefLabel::Head])];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![
            dirty_worktree("linked", Some(make_oid(1)), false),
            dirty_worktree("current", Some(make_oid(1)), true),
        ];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        let linked = positions
            .iter()
            .find(|position| position.worktree_idx == 0)
            .unwrap();
        let current = positions
            .iter()
            .find(|position| position.worktree_idx == 1)
            .unwrap();
        assert_eq!(current.node_lane, graph_rows[0].node_lane);
        assert_ne!(linked.node_lane, graph_rows[0].node_lane);
        assert_eq!(current.parent_lane, linked.parent_lane);
        assert!(worktree_targets_commit_immediately_above(&positions, 2, 0));
    }

    #[test]
    fn unloaded_worktree_head_has_no_false_parent_edge() {
        let commits = vec![make_commit(1, &[], vec![RefLabel::Head])];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![dirty_worktree("outside-window", Some(make_oid(9)), false)];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        assert_eq!(positions[0].commit_index, None);
        assert_eq!(positions[0].parent_lane, None);
        assert!(worktree_pass_through_edges(&positions[0], &graph_rows).is_empty());
        assert!(!worktree_targets_commit_immediately_above(&positions, 1, 0));
    }

    #[test]
    fn worktrees_with_no_loaded_head_share_a_lane_above_the_first_commit() {
        // Two on commits older than the loaded history, one with no commit yet.
        // A lane each would widen the graph by one per stale worktree.
        let commits = vec![
            make_commit(2, &[1], vec![RefLabel::Head]),
            make_commit(1, &[], Vec::new()),
        ];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![
            dirty_worktree("stale-a", Some(make_oid(8)), false),
            dirty_worktree("stale-b", Some(make_oid(9)), false),
            dirty_worktree("unborn", None, false),
        ];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        let rows: Vec<usize> = positions.iter().map(|p| p.list_index).collect();
        assert_eq!(rows, [0, 1, 2], "above every commit, in the order given");
        let lane = positions[0].node_lane;
        assert!(positions.iter().all(|p| p.node_lane == lane));
        assert_ne!(
            lane, graph_rows[0].node_lane,
            "not on the first commit's lane"
        );
        assert!(positions.iter().all(|p| p.parent_lane.is_none()));
        // Different lines of history keep different colours.
        let colours: HashSet<usize> = positions.iter().map(|p| p.color_index).collect();
        assert_eq!(colours.len(), positions.len());
        assert_eq!(
            lanes_in_view(0..positions.len(), &graph_rows, &[], &positions),
            lane + 1,
            "three rows are as wide as one"
        );
    }

    fn only_position(commits: &[CommitInfo], worktree: &WorktreeGraphInfo) -> WorktreeRowPosition {
        let graph_rows = compute_graph(commits);
        compute_worktree_row_positions(commits, &graph_rows, std::slice::from_ref(worktree))
            .remove(0)
    }

    #[test]
    fn a_worktree_on_an_unloaded_commit_names_it_like_the_loaded_hashes() {
        let commits = vec![make_commit(1, &[], vec![RefLabel::Head])];
        let worktree = dirty_worktree("stale", Some(make_oid(9)), false);
        let position = only_position(&commits, &worktree);

        let head = unloaded_worktree_head(&position, &worktree, &commits).expect("unloaded");
        assert_eq!(head.oid, make_oid(9));
        assert_eq!(head.short_id.len(), commits[0].short_id.len());
        assert!(make_oid(9).to_string().starts_with(head.short_id.as_ref()));
    }

    #[test]
    fn anchored_unborn_and_not_yet_loaded_rows_report_no_unloaded_head() {
        let commits = vec![make_commit(1, &[], vec![RefLabel::Head])];

        let anchored = dirty_worktree("main", Some(make_oid(1)), true);
        let position = only_position(&commits, &anchored);
        assert_eq!(unloaded_worktree_head(&position, &anchored, &commits), None);

        let unborn = dirty_worktree("unborn", None, false);
        let position = only_position(&commits, &unborn);
        assert_eq!(unloaded_worktree_head(&position, &unborn, &commits), None);

        // Before the first commits arrive every HEAD is unloaded; saying so
        // would flash a hash and a note on every row at each open.
        let position = only_position(&[], &anchored);
        assert_eq!(unloaded_worktree_head(&position, &anchored, &[]), None);
    }

    #[test]
    fn a_worktree_reveal_scrolls_to_the_rows_hanging_from_the_commit() {
        // 2 -> 1, two worktrees on 1 and one on 2.
        let commits = vec![
            make_commit(2, &[1], vec![RefLabel::Head]),
            make_commit(1, &[], Vec::new()),
        ];
        let graph_rows = compute_graph(&commits);
        let worktrees = vec![
            dirty_worktree("on-two", Some(make_oid(2)), true),
            dirty_worktree("on-one-a", Some(make_oid(1)), false),
            dirty_worktree("on-one-b", Some(make_oid(1)), false),
        ];
        let positions = compute_worktree_row_positions(&commits, &graph_rows, &worktrees);

        // List: on-two, commit 2, on-one-a, on-one-b, commit 1.
        assert_eq!(first_row_hanging_from(&positions, 1, 4), 2);
        assert_eq!(first_row_hanging_from(&positions, 0, 1), 0);
        // A commit no worktree is on is its own first row.
        assert_eq!(first_row_hanging_from(&[], 1, 1), 1);
    }

    // --- compute_breakdown ---

    #[test]
    fn compute_breakdown_empty() {
        let result = compute_breakdown(&[]);
        assert!(result.is_empty());
    }

    #[test]
    fn compute_breakdown_single_kind() {
        let files = vec![
            make_file_status(FileChangeKind::Modified),
            make_file_status(FileChangeKind::Modified),
        ];
        let result = compute_breakdown(&files);
        assert_eq!(result.get(&FileChangeKind::Modified), Some(&2));
        assert_eq!(result.len(), 1);
    }

    #[test]
    fn compute_breakdown_mixed_kinds() {
        let files = vec![
            make_file_status(FileChangeKind::Added),
            make_file_status(FileChangeKind::Modified),
            make_file_status(FileChangeKind::Deleted),
            make_file_status(FileChangeKind::Added),
        ];
        let result = compute_breakdown(&files);
        assert_eq!(result.get(&FileChangeKind::Added), Some(&2));
        assert_eq!(result.get(&FileChangeKind::Modified), Some(&1));
        assert_eq!(result.get(&FileChangeKind::Deleted), Some(&1));
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn compute_breakdown_all_kinds() {
        let kinds = [
            FileChangeKind::Added,
            FileChangeKind::Modified,
            FileChangeKind::Deleted,
            FileChangeKind::Renamed,
            FileChangeKind::Copied,
            FileChangeKind::TypeChange,
            FileChangeKind::Untracked,
            FileChangeKind::Conflicted,
        ];
        let files: Vec<FileStatus> = kinds.iter().copied().map(make_file_status).collect();
        let result = compute_breakdown(&files);
        assert_eq!(result.len(), 8);
        for kind in &kinds {
            assert_eq!(result.get(kind), Some(&1));
        }
    }

    #[test]
    fn drag_threshold_ignores_click_jitter() {
        let start = Point::new(px(100.), px(100.));
        assert!(!drag_threshold_exceeded(
            start,
            Point::new(px(105.), px(95.))
        ));
    }

    #[test]
    fn drag_threshold_accepts_horizontal_or_vertical_motion() {
        let start = Point::new(px(100.), px(100.));
        assert!(drag_threshold_exceeded(
            start,
            Point::new(px(106.), px(100.))
        ));
        assert!(drag_threshold_exceeded(
            start,
            Point::new(px(100.), px(94.))
        ));
    }

    #[test]
    fn case_insensitive_search_handles_ascii_without_field_copies() {
        assert!(contains_case_insensitive(
            "Fix GitHub CACHE",
            "github cache"
        ));
        assert!(!contains_case_insensitive("Fix GitHub cache", "gitlab"));
        assert!(contains_case_insensitive("anything", ""));
    }

    #[test]
    fn case_insensitive_search_preserves_unicode_behavior() {
        assert!(contains_case_insensitive("CAFÉ", "café"));
    }

    // --- absolute dates ---
    // Shown in local time, so the instants sit mid-year where no time zone
    // can move them into another year.

    #[test]
    fn a_short_date_names_the_year_only_when_it_is_not_this_one() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-07-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let this_year = chrono::DateTime::parse_from_rfc3339("2026-06-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let last_year = chrono::DateTime::parse_from_rfc3339("2025-06-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let this_year = format_short_date(&this_year, now);
        let last_year = format_short_date(&last_year, now);
        assert!(
            this_year.starts_with("Jun") && !this_year.contains("2026"),
            "{this_year}"
        );
        assert!(
            last_year.starts_with("Jun") && last_year.ends_with(", 2025"),
            "{last_year}"
        );
    }

    #[test]
    fn the_full_date_carries_the_year_and_time() {
        let time = chrono::DateTime::parse_from_rfc3339("2025-06-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let full = format_full_date(&time);
        assert!(full.contains("Jun"), "{full}");
        assert!(full.contains("2025"), "{full}");
        assert!(full.contains(':'), "{full}");
    }

    // --- node painting ---

    #[test]
    fn only_nodes_with_a_halo_clear_the_lines_under_them() {
        assert_eq!(node_clear_radius(NodeKind::Normal, 1.0), None);
        for scale in [0.75_f32, 1.0, 1.25] {
            for kind in [NodeKind::Head, NodeKind::Merge] {
                let radius = node_clear_radius(kind, scale).unwrap();
                // The disc must stay inside the row (see `paint`).
                assert!(radius * 2.0 <= 32.0 * scale, "{kind:?} at {scale}");
            }
            let halo = head_avatar_halo_radius(scale) + HEAD_HALO_STROKE / 2.0;
            assert!(halo * 2.0 <= 32.0 * scale, "the avatar's halo at {scale}");
            assert!(halo > GRAPH_AVATAR_SIZE / 2.0 * scale);
            for avatars in [false, true] {
                assert!(pending_node_radius(avatars, scale) * 2.0 <= 32.0 * scale);
            }
        }
    }

    // --- format_relative_time ---

    /// The date column's relative label for `time`, seen at `now`.
    fn format_relative_time(
        time: &chrono::DateTime<chrono::Utc>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> SharedString {
        Age::between(time, now).label()
    }

    #[test]
    fn format_relative_time_just_now() {
        let now = Utc::now();
        assert_eq!(format_relative_time(&now, now), "just now");
    }

    #[test]
    fn format_relative_time_minutes() {
        let now = Utc::now();
        let t = now - Duration::minutes(30);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "30m ago");
    }

    #[test]
    fn format_relative_time_hours() {
        let now = Utc::now();
        let t = now - Duration::hours(5);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "5h ago");
    }

    #[test]
    fn format_relative_time_days() {
        let now = Utc::now();
        let t = now - Duration::days(3);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "3d ago");
    }

    #[test]
    fn format_relative_time_weeks() {
        let now = Utc::now();
        let t = now - Duration::weeks(2);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "2w ago");
    }

    #[test]
    fn format_relative_time_months() {
        let now = Utc::now();
        let t = now - Duration::days(60);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "2mo ago");
    }

    #[test]
    fn format_relative_time_years() {
        let now = Utc::now();
        let t = now - Duration::days(400);
        let result = format_relative_time(&t, now);
        assert_eq!(result, "1y ago");
    }

    #[test]
    fn date_labels_share_a_label_between_rows_of_the_same_age() {
        let now = Utc::now();
        let mut labels = DateLabels::default();
        let first = labels.label(&(now - Duration::days(3)), now, false);
        let second = labels.label(&(now - Duration::days(3) - Duration::hours(2)), now, false);
        assert_eq!(first, format_relative_time(&(now - Duration::days(3)), now));
        assert_eq!(first, second);
        assert_eq!(labels.relative.len(), 1, "the label is formatted once");
    }

    #[test]
    fn date_labels_follow_the_clock() {
        let time = Utc::now();
        let mut labels = DateLabels::default();
        assert_eq!(labels.label(&time, time, false), "just now");
        assert_eq!(
            labels.label(&time, time + Duration::minutes(5), false),
            format_relative_time(&time, time + Duration::minutes(5))
        );
    }

    #[test]
    fn absolute_date_labels_match_the_short_date() {
        let now = Utc::now();
        let time = now - Duration::days(40);
        let mut labels = DateLabels::default();
        assert_eq!(
            labels.label(&time, now, true),
            SharedString::from(format_short_date(&time, now))
        );
    }

    // ── Row text ──────────────────────────────────────────────────────

    #[test]
    fn row_text_carries_what_a_row_shows() {
        let mut commit = make_commit(1, &[], Vec::new());
        commit.author.name = "ada lovelace byron".to_string();
        commit.author.email = "ada@example.com".to_string();
        let text = CommitRowText::new(&commit, &[]);
        assert_eq!(text.summary, commit.summary);
        assert_eq!(text.short_id, commit.short_id);
        assert_eq!(text.author, "ada lovelace byron");
        assert_eq!(text.author_email, "ada@example.com");
        assert_eq!(
            text.author_with_email,
            "ada lovelace byron <ada@example.com>"
        );
        assert_eq!(text.initials, "AL");
    }

    #[test]
    fn initials_survive_odd_names() {
        assert_eq!(author_initials(""), "");
        assert_eq!(author_initials("  cher  "), "C");
        assert_eq!(author_initials("émile zola"), "ÉZ");
    }

    // ── Search ────────────────────────────────────────────────────────

    #[test]
    fn search_matches_message_author_email_and_sha() {
        let mut commits = vec![
            make_commit(1, &[], Vec::new()),
            make_commit(2, &[1], Vec::new()),
            make_commit(3, &[2], Vec::new()),
        ];
        commits[0].message = "Fix the parser\n\nIt choked on tabs.".to_string();
        commits[1].author.name = "Grace Hopper".to_string();
        commits[2].author.email = "someone@compilers.example".to_string();

        assert_eq!(search_commits(&commits, "choked"), vec![0]);
        assert_eq!(search_commits(&commits, "hopper"), vec![1]);
        assert_eq!(search_commits(&commits, "compilers"), vec![2]);
        assert_eq!(
            search_commits(&commits, &commits[1].short_id.to_lowercase()),
            vec![1]
        );
        assert!(search_commits(&commits, "absent").is_empty());
    }

    #[test]
    fn search_finds_a_phrase_that_crosses_a_wrapped_subject() {
        let mut commits = vec![make_commit(1, &[], Vec::new())];
        commits[0].summary = "Teach the parser about tabs".to_string();
        commits[0].message = "Teach the parser
about tabs

Body."
            .to_string();

        assert_eq!(search_commits(&commits, "parser about"), vec![0]);
    }

    // ── Column resize ─────────────────────────────────────────────────

    #[test]
    fn column_widths_round_trip_through_settings() {
        let widths = ColumnWidths {
            author: 210.0,
            date: 95.0,
            graph_max: 640.0,
        };
        let mut settings = rgitui_settings::AppSettings::default();
        widths.write_to(&mut settings);
        assert_eq!(ColumnWidths::from_settings(&settings), widths);
    }

    // ── Row ↔ commit index mapping ────────────────────────────────────

    /// The list indices worktree rows occupy for a real layout, so the mapping
    /// tests below are pinned to what `compute_worktree_row_positions` produces
    /// rather than to a hand-guessed arrangement.
    fn worktree_rows_for(commits: &[CommitInfo], worktrees: &[WorktreeGraphInfo]) -> Vec<usize> {
        let graph_rows = compute_graph(commits);
        compute_worktree_row_positions(commits, &graph_rows, worktrees)
            .iter()
            .map(|position| position.list_index)
            .collect()
    }

    #[test]
    fn rows_map_to_commits_one_to_one_without_worktree_rows() {
        for commit_index in 0..3 {
            assert_eq!(
                row_for_commit_index(&[], 3, commit_index),
                Some(commit_index)
            );
            assert_eq!(commit_index_for_row(&[], commit_index), Some(commit_index));
        }
        assert_eq!(row_for_commit_index(&[], 3, 3), None);
    }

    #[test]
    fn an_interleaved_worktree_row_shifts_every_commit_below_it() {
        // 3 -> 2 -> 1 with a dirty worktree on commit 2 (commit index 1), whose
        // pseudo-node therefore takes the row commit 2 used to sit on.
        let commits = vec![
            make_commit(3, &[2], vec![RefLabel::Head]),
            make_commit(2, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ];
        let worktrees = vec![dirty_worktree("wip", Some(make_oid(2)), false)];
        let worktree_rows = worktree_rows_for(&commits, &worktrees);
        assert_eq!(worktree_rows, vec![1]);

        // The commit above the worktree row keeps its row; the ones below shift.
        assert_eq!(row_for_commit_index(&worktree_rows, 3, 0), Some(0));
        assert_eq!(row_for_commit_index(&worktree_rows, 3, 1), Some(2));
        assert_eq!(row_for_commit_index(&worktree_rows, 3, 2), Some(3));

        assert_eq!(commit_index_for_row(&worktree_rows, 0), Some(0));
        // The worktree row itself is not a commit.
        assert_eq!(commit_index_for_row(&worktree_rows, 1), None);
        assert_eq!(commit_index_for_row(&worktree_rows, 2), Some(1));
        assert_eq!(commit_index_for_row(&worktree_rows, 3), Some(2));
    }

    #[test]
    fn several_worktree_rows_round_trip_through_the_mapping() {
        let commits = vec![
            make_commit(4, &[3], vec![RefLabel::Head]),
            make_commit(3, &[2], Vec::new()),
            make_commit(2, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ];
        let worktrees = vec![
            dirty_worktree("current", Some(make_oid(4)), true),
            dirty_worktree("other", Some(make_oid(2)), false),
        ];
        let worktree_rows = worktree_rows_for(&commits, &worktrees);
        assert_eq!(worktree_rows.len(), 2);

        for commit_index in 0..commits.len() {
            let row = row_for_commit_index(&worktree_rows, commits.len(), commit_index)
                .expect("every commit has a row");
            assert!(
                !worktree_rows.contains(&row),
                "commit {commit_index} was mapped onto worktree row {row}"
            );
            assert_eq!(
                commit_index_for_row(&worktree_rows, row),
                Some(commit_index)
            );
        }
        for row in &worktree_rows {
            assert_eq!(commit_index_for_row(&worktree_rows, *row), None);
        }
    }

    // ── Selection set mechanics ───────────────────────────────────────

    fn members(selection: &CommitSelection) -> Vec<usize> {
        selection.iter().collect()
    }

    #[test]
    fn a_plain_selection_holds_one_commit_and_anchors_there() {
        let mut selection = CommitSelection::default();
        selection.replace(4);
        assert_eq!(members(&selection), vec![4]);
        assert_eq!(selection.anchor(), Some(4));
        assert_eq!(selection.len(), 1);

        // A second plain selection replaces the first — this is the click and
        // `j`/`k` path, which must behave exactly as it did before multi-select.
        selection.replace(7);
        assert_eq!(members(&selection), vec![7]);
        assert_eq!(selection.anchor(), Some(7));
    }

    #[test]
    fn toggling_adds_and_removes_single_commits() {
        let mut selection = CommitSelection::default();
        selection.replace(2);
        selection.toggle(5);
        selection.toggle(8);
        assert_eq!(members(&selection), vec![2, 5, 8]);
        assert!(selection.contains(5));

        selection.toggle(5);
        assert_eq!(members(&selection), vec![2, 8]);
        assert!(!selection.contains(5));
        // The anchor follows the toggled row even when it was removed.
        assert_eq!(selection.anchor(), Some(5));
    }

    #[test]
    fn extending_grows_a_range_from_the_anchor_in_both_directions() {
        let mut selection = CommitSelection::default();
        selection.replace(3);
        selection.extend_to(5);
        assert_eq!(members(&selection), vec![3, 4, 5]);
        // Re-extending replaces the previous range instead of accumulating.
        selection.extend_to(4);
        assert_eq!(members(&selection), vec![3, 4]);
        // Crossing the anchor selects the other side of it, anchor unmoved.
        selection.extend_to(1);
        assert_eq!(members(&selection), vec![1, 2, 3]);
        assert_eq!(selection.anchor(), Some(3));
    }

    #[test]
    fn extending_keeps_what_was_selected_when_the_anchor_was_set() {
        let mut selection = CommitSelection::default();
        selection.replace(0);
        selection.toggle(4);
        selection.extend_to(6);
        assert_eq!(members(&selection), vec![0, 4, 5, 6]);
    }

    #[test]
    fn extending_without_an_anchor_selects_just_the_target() {
        let mut selection = CommitSelection::default();
        selection.extend_to(9);
        assert_eq!(members(&selection), vec![9]);
        assert_eq!(selection.anchor(), Some(9));
    }

    #[test]
    fn a_plain_selection_resets_the_anchor_and_drops_the_rest() {
        let mut selection = CommitSelection::default();
        selection.replace(2);
        selection.extend_to(6);
        assert_eq!(selection.len(), 5);

        selection.replace(6);
        assert_eq!(members(&selection), vec![6]);
        assert_eq!(selection.anchor(), Some(6));
        // Extending after the reset grows from the new anchor only.
        selection.extend_to(8);
        assert_eq!(members(&selection), vec![6, 7, 8]);
    }

    #[test]
    fn clearing_drops_the_selection_and_the_anchor() {
        let mut selection = CommitSelection::default();
        selection.replace(1);
        selection.extend_to(3);
        selection.clear();
        assert_eq!(members(&selection), Vec::<usize>::new());
        assert_eq!(selection.anchor(), None);
        assert_eq!(selection.len(), 0);
    }

    #[test]
    fn a_restored_selection_keeps_its_members_and_anchor() {
        let selection = CommitSelection::from_parts([5, 2, 3], Some(2));
        assert_eq!(members(&selection), vec![2, 3, 5]);
        assert_eq!(selection.anchor(), Some(2));

        // Everything the reload dropped leaves nothing to anchor to.
        let emptied = CommitSelection::from_parts([], Some(2));
        assert_eq!(emptied.anchor(), None);
    }

    /// A keyboard extension steps in commit space, so a worktree row between two
    /// commits is stepped straight over and the selection stays contiguous — which
    /// is what the squash validator needs.
    #[test]
    fn a_selection_spanning_a_worktree_row_is_contiguous_in_commit_space() {
        let commits = vec![
            make_commit(3, &[2], vec![RefLabel::Head]),
            make_commit(2, &[1], Vec::new()),
            make_commit(1, &[], Vec::new()),
        ];
        let worktrees = vec![dirty_worktree("wip", Some(make_oid(2)), false)];
        let worktree_rows = worktree_rows_for(&commits, &worktrees);
        assert_eq!(worktree_rows, vec![1]);

        let mut selection = CommitSelection::default();
        selection.replace(0);
        selection.extend_to(1);
        assert_eq!(members(&selection), vec![0, 1]);

        // The two selected commits are two rows apart because the worktree row
        // sits between them, and neither maps onto that row.
        let rows: Vec<usize> = selection
            .iter()
            .map(|commit_index| {
                row_for_commit_index(&worktree_rows, commits.len(), commit_index)
                    .expect("selected commits have rows")
            })
            .collect();
        assert_eq!(rows, vec![0, 2]);
        assert!(rows.iter().all(|row| !worktree_rows.contains(row)));
    }

    // ── what the painter draws joins up ─────────────────────────────

    /// The lanes the painter draws across a row's top and bottom edges, read
    /// through `edge_stroke` exactly as the canvas does, plus the approach
    /// segment above the node.
    fn painted_row_edges(row: &GraphRow, has_incoming: bool) -> (Vec<usize>, Vec<usize>) {
        let mut top: Vec<usize> = Vec::new();
        let mut bottom: Vec<usize> = Vec::new();
        for edge in &row.edges {
            let stroke = edge_stroke(edge, row.node_lane);
            top.extend(stroke.top_lane);
            bottom.extend(stroke.bottom_lane);
        }
        if has_incoming {
            top.push(row.node_lane);
        }
        top.sort_unstable();
        top.dedup();
        bottom.sort_unstable();
        bottom.dedup();
        (top, bottom)
    }

    fn assert_painted_rows_join(commits: &[CommitInfo]) {
        let rows = compute_graph(commits);
        let mut bottom_above: Vec<usize> = Vec::new();
        for row in &rows {
            let (top, bottom) = painted_row_edges(row, row.has_incoming);
            assert_eq!(
                top, bottom_above,
                "row {} does not meet the row above: {row:?}",
                row.commit_index
            );
            bottom_above = bottom;
        }
    }

    fn main_ref() -> Vec<RefLabel> {
        vec![RefLabel::LocalBranch("main".into())]
    }

    #[test]
    fn edge_strokes_follow_the_three_shapes() {
        let edge = |from_lane, to_lane| GraphEdge {
            from_lane,
            to_lane,
            color_index: 0,
            is_merge: false,
        };
        assert_eq!(
            edge_stroke(&edge(2, 2), 0),
            EdgeStroke {
                shape: EdgeShape::Straight,
                top_lane: Some(2),
                bottom_lane: Some(2)
            },
            "a lane passing through runs top to bottom"
        );
        assert_eq!(
            edge_stroke(&edge(0, 0), 0),
            EdgeStroke {
                shape: EdgeShape::Straight,
                top_lane: None,
                bottom_lane: Some(0)
            },
            "the node's own line starts at the node"
        );
        assert_eq!(
            edge_stroke(&edge(1, 0), 1),
            EdgeStroke {
                shape: EdgeShape::OutOfNode,
                top_lane: None,
                bottom_lane: Some(0)
            },
            "a branch-off leaves the node and reaches the bottom on its new lane"
        );
        assert_eq!(
            edge_stroke(&edge(2, 0), 0),
            EdgeStroke {
                shape: EdgeShape::IntoNode,
                top_lane: Some(2),
                bottom_lane: None
            },
            "a merge-in arrives at the top and ends at the node"
        );
    }

    #[test]
    fn the_curve_from_head_reaches_mains_tip_one_row_down() {
        // The owner's screenshot: HEAD one commit ahead of main.
        let commits = vec![
            make_commit(
                10,
                &[20],
                vec![RefLabel::Head, RefLabel::LocalBranch("feature".into())],
            ),
            make_commit(20, &[30], main_ref()),
            make_commit(30, &[], Vec::new()),
        ];
        let rows = compute_graph(&commits);
        let (_, bottom) = painted_row_edges(&rows[0], rows[0].has_incoming);
        let (top, _) = painted_row_edges(&rows[1], rows[1].has_incoming);
        assert_eq!(bottom, vec![0]);
        assert_eq!(top, vec![0], "main's tip draws the line down to its dot");
        assert_painted_rows_join(&commits);
    }

    #[test]
    fn painted_joins_hold_for_every_shape() {
        let shapes: Vec<Vec<CommitInfo>> = vec![
            // merge and fork point
            vec![
                make_commit(1, &[2, 3], vec![RefLabel::Head]),
                make_commit(2, &[4], Vec::new()),
                make_commit(3, &[4], Vec::new()),
                make_commit(4, &[], Vec::new()),
            ],
            // branch tip next to HEAD, and a root
            vec![
                make_commit(1, &[3], vec![RefLabel::Head]),
                make_commit(2, &[3], vec![RefLabel::LocalBranch("tip".into())]),
                make_commit(3, &[], Vec::new()),
            ],
            // octopus merge
            vec![
                make_commit(1, &[2, 3, 4], vec![RefLabel::Head]),
                make_commit(2, &[5], Vec::new()),
                make_commit(3, &[5], Vec::new()),
                make_commit(4, &[5], Vec::new()),
                make_commit(5, &[], Vec::new()),
            ],
            // a lane passing through rows on other lanes, two roots
            vec![
                make_commit(1, &[3], vec![RefLabel::Head]),
                make_commit(2, &[4], vec![RefLabel::LocalBranch("side".into())]),
                make_commit(3, &[5], Vec::new()),
                make_commit(4, &[], Vec::new()),
                make_commit(5, &[], Vec::new()),
            ],
            // HEAD ahead of a main that merged a feature
            vec![
                make_commit(
                    20,
                    &[1],
                    vec![RefLabel::Head, RefLabel::LocalBranch("topic".into())],
                ),
                make_commit(1, &[2, 4], main_ref()),
                make_commit(2, &[3], Vec::new()),
                make_commit(4, &[3], Vec::new()),
                make_commit(3, &[], Vec::new()),
            ],
        ];
        for commits in &shapes {
            assert_painted_rows_join(commits);
        }
    }

    #[test]
    fn the_working_row_joins_its_head_commit() {
        // HEAD has a child above it on another branch, so the pending-changes
        // node takes a side lane and curves back to HEAD's lane at the bottom
        // of its row; HEAD's row draws the line from its top down to its dot.
        let commits = vec![
            make_commit(3, &[2], vec![RefLabel::LocalBranch("child".into())]),
            make_commit(2, &[1], vec![RefLabel::Head]),
            make_commit(1, &[], Vec::new()),
        ];
        let rows = compute_graph(&commits);
        let worktrees = vec![dirty_worktree("main", Some(make_oid(2)), true)];
        let positions = compute_worktree_row_positions(&commits, &rows, &worktrees);
        let position = &positions[0];
        let parent_lane = position.parent_lane.expect("anchored to HEAD");

        // The working row draws each crossing lane straight down at its
        // source lane, as its canvas does.
        let mut bottom: Vec<usize> = worktree_pass_through_edges(position, &rows)
            .iter()
            .map(|edge| edge.from_lane)
            .chain([parent_lane])
            .collect();
        bottom.sort_unstable();
        bottom.dedup();

        let head = &rows[1];
        let (top, _) = painted_row_edges(head, true);
        assert_eq!(
            bottom, top,
            "the working row meets HEAD's row: {position:?}"
        );
    }

    #[test]
    fn an_avatar_on_a_node_stays_inside_its_cell() {
        for scale in [0.75_f32, 1.0, 1.25] {
            let row_height = 32.0 * scale;
            for lanes in 1..12 {
                for max_width in [MIN_GRAPH_COLUMN_WIDTH, 120.0, 400.0] {
                    let column = graph_column_width(lanes, max_width);
                    for lane in 0..lanes + 3 {
                        let (node_x, _) = node_center_x(lane, column);
                        let (left, top, size) = graph_avatar_bounds(node_x, row_height, scale);
                        assert!(
                            left >= 0.0,
                            "lane {lane} spills left of a {column}px column"
                        );
                        assert!(
                            left + size <= column,
                            "lane {lane} spills right of a {column}px column at {scale}"
                        );
                        assert!(top >= 0.0 && top + size <= row_height, "scale {scale}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_avatar_shows_once_where_the_setting_puts_it() {
        use GraphNodeStyle::{Avatars, Dots};
        assert_eq!(avatar_placement(Avatars, true, true), (true, false));
        assert_eq!(avatar_placement(Dots, true, true), (false, true));
        assert_eq!(
            avatar_placement(Avatars, true, false),
            (false, true),
            "with the lanes hidden the avatar moves beside the author"
        );
        assert_eq!(avatar_placement(Dots, true, false), (false, true));
        for style in [Avatars, Dots] {
            for lanes in [true, false] {
                assert_eq!(avatar_placement(style, false, lanes), (false, false));
            }
        }
    }
}
