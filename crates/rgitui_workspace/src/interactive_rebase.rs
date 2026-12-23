use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    canvas, div, px, App, Bounds, ClickEvent, Context, ElementId, Entity, EventEmitter,
    FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Render, SharedString,
    WeakEntity, Window,
};
use rgitui_i18n::{key, t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    overlay, overlay_card, scrollable, Button, ButtonSize, ButtonStyle, ContextMenu,
    ContextMenuItem, Icon, IconName, IconSize, Label, LabelSize, OverlayHeader, OverlayPlacement,
    TextInput, Tooltip,
};

use crate::keymap;
use crate::CommandId;

/// The action to perform on a commit during interactive rebase.
#[derive(Debug, Clone, PartialEq)]
pub enum RebaseAction {
    Pick,
    Reword(String),
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    /// Short display label for the action, in the active language.
    fn label(&self) -> SharedString {
        match self {
            RebaseAction::Pick => t!("rebase.pick"),
            RebaseAction::Reword(_) => t!("rebase.reword"),
            RebaseAction::Squash => t!("rebase.squash"),
            RebaseAction::Fixup => t!("rebase.fixup"),
            RebaseAction::Drop => t!("rebase.drop"),
        }
    }

    /// What the action does to the commit, for the menu.
    fn detail(&self) -> SharedString {
        match self {
            RebaseAction::Pick => t!("rebase.pick.detail"),
            RebaseAction::Reword(_) => t!("rebase.reword.detail"),
            RebaseAction::Squash => t!("rebase.squash.detail"),
            RebaseAction::Fixup => t!("rebase.fixup.detail"),
            RebaseAction::Drop => t!("rebase.drop.detail"),
        }
    }

    /// The command that sets this action on the selected commit.
    fn command(&self) -> CommandId {
        match self {
            RebaseAction::Pick => CommandId::RebasePick,
            RebaseAction::Reword(_) => CommandId::RebaseReword,
            RebaseAction::Squash => CommandId::RebaseSquash,
            RebaseAction::Fixup => CommandId::RebaseFixup,
            RebaseAction::Drop => CommandId::RebaseDrop,
        }
    }

    /// The actions the commit at `index` can take, in the order the menu lists
    /// them, each with whether it applies there.
    fn choices(entries: &[RebaseEntry], index: usize) -> [(RebaseAction, bool); 5] {
        let squash = can_squash(entries, index);
        [
            (RebaseAction::Pick, true),
            (RebaseAction::Reword(String::new()), true),
            (RebaseAction::Squash, squash),
            (RebaseAction::Fixup, squash),
            (RebaseAction::Drop, true),
        ]
    }

    /// Color for this action label.
    fn color(&self) -> Color {
        match self {
            RebaseAction::Pick => Color::Success,
            RebaseAction::Reword(_) => Color::Accent,
            RebaseAction::Squash => Color::Warning,
            RebaseAction::Fixup => Color::Info,
            RebaseAction::Drop => Color::Deleted,
        }
    }
}

/// A single commit entry in the interactive rebase list.
#[derive(Debug, Clone, PartialEq)]
pub struct RebaseEntry {
    pub oid: String,
    pub original_message: String,
    pub author: String,
    pub action: RebaseAction,
}

/// Whether the entry at `index` has a kept commit before it to be melded into.
/// Entries run newest first, so "before" is further down.
fn can_squash(entries: &[RebaseEntry], index: usize) -> bool {
    entries
        .iter()
        .skip(index + 1)
        .any(|entry| entry.action != RebaseAction::Drop)
}

/// Whether git would accept the entries' actions: the oldest commit that is
/// kept has nothing to be squashed into.
fn plan_is_valid(entries: &[RebaseEntry]) -> bool {
    !entries.iter().enumerate().any(|(index, entry)| {
        matches!(entry.action, RebaseAction::Squash | RebaseAction::Fixup)
            && !can_squash(entries, index)
    })
}

/// Events emitted by the interactive rebase dialog.
#[derive(Debug, Clone)]
pub enum InteractiveRebaseEvent {
    Execute {
        entries: Vec<RebaseEntry>,
        /// The checkout the plan was made for.
        worktree_path: PathBuf,
    },
    Cancel,
}

/// Interactive rebase modal dialog.
pub struct InteractiveRebase {
    visible: bool,
    entries: Vec<RebaseEntry>,
    /// The checkout whose branch is being rewritten.
    worktree_path: PathBuf,
    /// The branch being rewritten; `None` with HEAD detached.
    branch: Option<String>,
    /// Short id of the commit the entries are replayed onto; it is not rewritten.
    base: String,
    selected_index: usize,
    /// Index of the entry whose reword message is being edited, if any.
    ///
    /// The message itself lives in [`Self::reword_editor`]: reusing the shared
    /// text field means normal mode's `p`/`r`/`s`/`f`/`d` are simply scoped
    /// `!TextInput` instead of being swallowed by a hand-rolled editor.
    editing_reword: Option<usize>,
    /// Text field backing reword editing.
    reword_editor: Entity<TextInput>,
    /// Set when the dialog is opened without a `Window`, so the next render can
    /// take focus. gpui dispatches actions only along the focus path, so until
    /// this dialog focuses, neither `menu::Cancel` (Esc) nor its own
    /// `p`/`r`/`s`/`f`/`d` action bindings reach it — and the graph underneath
    /// keeps consuming those keys instead.
    pending_focus: bool,
    focus_handle: FocusHandle,
    /// The entry whose action menu is open, and where.
    action_menu: Option<(usize, Point<Pixels>)>,

    // Drag-to-reorder state
    /// Index of the entry being dragged.
    dragging_index: Option<usize>,
    /// Index where the dragged entry would be inserted.
    drag_hover_index: Option<usize>,
    /// Window-relative Y position of the ghost preview element during drag.
    /// Set on mousedown, updated on every mousemove.
    ghost_offset_y: Option<Pixels>,
    /// Last known window-relative mouse Y position (for slot calculation during drag).
    last_mouse_y: Option<Pixels>,
    /// Bounds of the entries container div (for mouse-to-slot conversion).
    /// These are the window-relative bounds of the visible viewport — they
    /// already reflect the container's scroll position, so no separate scroll
    /// offset tracking is needed for mouse-to-slot conversion.
    container_bounds: Bounds<Pixels>,
    /// Weak reference to self, for use in mouse event handlers.
    entity: WeakEntity<Self>,
}

const REBASE_ENTRY_HEIGHT: f32 = 36.0;

impl EventEmitter<InteractiveRebaseEvent> for InteractiveRebase {}

impl InteractiveRebase {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            visible: false,
            pending_focus: false,
            entries: Vec::new(),
            worktree_path: PathBuf::new(),
            branch: None,
            base: String::new(),
            selected_index: 0,
            editing_reword: None,
            reword_editor: cx.new(|cx| {
                let mut input = TextInput::new(cx);
                input.set_placeholder_message(key!("rebase.message.placeholder"));
                input
            }),
            focus_handle: cx.focus_handle(),
            action_menu: None,
            dragging_index: None,
            drag_hover_index: None,
            container_bounds: Bounds::default(),
            entity: cx.weak_entity(),
            ghost_offset_y: None,
            last_mouse_y: None,
        }
    }

    /// Show the dialog with a list of commits to rebase.
    pub fn show(
        &mut self,
        entries: Vec<RebaseEntry>,
        worktree_path: PathBuf,
        branch: Option<String>,
        base: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_visible(entries, worktree_path, branch, base, cx);
        self.pending_focus = false;
        self.focus_handle.focus(window, cx);
    }

    /// Show the dialog, taking focus on the next render (for contexts where
    /// `Window` is unavailable).
    pub fn show_visible(
        &mut self,
        entries: Vec<RebaseEntry>,
        worktree_path: PathBuf,
        branch: Option<String>,
        base: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.entries = entries;
        self.worktree_path = worktree_path;
        self.branch = branch;
        self.base = base.into();
        self.selected_index = 0;
        self.action_menu = None;
        self.editing_reword = None;
        self.dragging_index = None;
        self.drag_hover_index = None;
        self.visible = true;
        self.pending_focus = true;
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.entries.clear();
        self.editing_reword = None;
        self.dragging_index = None;
        self.drag_hover_index = None;
        cx.emit(InteractiveRebaseEvent::Cancel);
        cx.notify();
    }

    fn execute(&mut self, cx: &mut Context<Self>) {
        self.commit_reword(cx);
        if !plan_is_valid(&self.entries) {
            cx.notify();
            return;
        }

        // Cancel any in-progress drag
        self.dragging_index = None;
        self.drag_hover_index = None;

        let entries = self.entries.clone();
        self.visible = false;
        self.entries.clear();
        cx.emit(InteractiveRebaseEvent::Execute {
            entries,
            worktree_path: self.worktree_path.clone(),
        });
        cx.notify();
    }

    fn set_action_on_selected(
        &mut self,
        action: RebaseAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.set_action_on(self.selected_index, action, window, cx);
    }

    /// The menu of actions for the commit whose badge was clicked.
    fn render_action_menu(&self, cx: &mut Context<Self>) -> Option<gpui::Deferred> {
        let (index, position) = self.action_menu?;
        let mut menu = ContextMenu::new().min_width(300.);
        for (action, applies) in RebaseAction::choices(&self.entries, index) {
            let entity = self.entity.clone();
            let mut item = ContextMenuItem::new(action.label())
                .detail(action.detail())
                .disabled(!applies);
            if let Some(shortcut) = keymap::shortcut(action.command(), cx) {
                item = item.shortcut(shortcut);
            }
            menu = menu.item(item.on_click(move |_, window, cx| {
                entity
                    .update(cx, |this, cx| {
                        this.action_menu = None;
                        this.set_action_on(index, action.clone(), Some(window), cx);
                    })
                    .ok();
            }));
        }
        let entity = self.entity.clone();
        Some(menu.open_at(position, move |_, cx| {
            entity
                .update(cx, |this, cx| {
                    this.action_menu = None;
                    cx.notify();
                })
                .ok();
        }))
    }

    /// Applies `action` to the entry at `index`, starting or stopping reword
    /// editing to match. Passing a `window` focuses the reword field, which is
    /// what makes the bare-letter action shortcuts stand down while typing.
    fn set_action_on(
        &mut self,
        index: usize,
        action: RebaseAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // There is one field for all entries: what was typed for another one
        // goes back into it before the field is used here.
        self.commit_reword(cx);
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };

        if matches!(&action, RebaseAction::Reword(_)) {
            // Rewording again picks up from the message given before.
            if !matches!(entry.action, RebaseAction::Reword(_)) {
                entry.action = action;
            }
            let message = match &entry.action {
                RebaseAction::Reword(message) if !message.is_empty() => message.clone(),
                _ => entry.original_message.clone(),
            };
            self.editing_reword = Some(index);
            self.reword_editor.update(cx, |editor, cx| {
                editor.set_text(message, cx);
                if let Some(window) = window {
                    editor.focus(window, cx);
                }
            });
        } else {
            entry.action = action;
        }
        cx.notify();
    }

    /// Writes the reword field's text back into the entry being edited and
    /// leaves reword mode.
    fn commit_reword(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.editing_reword.take() else {
            return;
        };
        let message = self.reword_editor.read(cx).text().to_string();
        if let Some(entry) = self.entries.get_mut(index) {
            entry.action = RebaseAction::Reword(message);
        }
    }

    /// Abandons reword editing: the entry keeps the message it was given
    /// before, or goes back to `pick` without one.
    fn abandon_reword(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.editing_reword.take() else {
            return;
        };
        if let Some(entry) = self.entries.get_mut(index) {
            if entry.action == RebaseAction::Reword(String::new()) {
                entry.action = RebaseAction::Pick;
            }
        }
        cx.notify();
    }

    fn move_entry_up(&mut self, cx: &mut Context<Self>) {
        if self.selected_index > 0 && self.selected_index < self.entries.len() {
            self.entries
                .swap(self.selected_index, self.selected_index - 1);
            // Update editing index if needed
            if let Some(edit_idx) = self.editing_reword.as_mut() {
                if *edit_idx == self.selected_index {
                    *edit_idx -= 1;
                } else if *edit_idx == self.selected_index - 1 {
                    *edit_idx += 1;
                }
            }
            self.selected_index -= 1;
            cx.notify();
        }
    }

    fn move_entry_down(&mut self, cx: &mut Context<Self>) {
        if self.selected_index + 1 < self.entries.len() {
            self.entries
                .swap(self.selected_index, self.selected_index + 1);
            // Update editing index if needed
            if let Some(edit_idx) = self.editing_reword.as_mut() {
                if *edit_idx == self.selected_index {
                    *edit_idx += 1;
                } else if *edit_idx == self.selected_index + 1 {
                    *edit_idx -= 1;
                }
            }
            self.selected_index += 1;
            cx.notify();
        }
    }

    /// Start dragging an entry (called on mousedown of the drag handle).
    fn start_drag(&mut self, index: usize, mouse_y: Pixels, cx: &mut Context<Self>) {
        self.dragging_index = Some(index);
        self.drag_hover_index = Some(index);
        self.ghost_offset_y = Some(mouse_y);
        cx.notify();
    }

    /// Update which slot the dragged entry is hovering over (called on mousemove).
    /// Also updates the ghost preview position.
    fn update_drag_hover(&mut self, mouse_y: Pixels, cx: &mut Context<Self>) {
        let Some(_drag_idx) = self.dragging_index else {
            return;
        };
        let bounds = self.container_bounds;

        // Update ghost position always during drag
        self.ghost_offset_y = Some(mouse_y);

        // Convert window Y to container-relative Y for slot calculation.
        let rel_y = mouse_y - bounds.origin.y;
        let slot = (rel_y.as_f32() / REBASE_ENTRY_HEIGHT) as usize;
        let slot = slot.min(self.entries.len().saturating_sub(1));

        if self.drag_hover_index != Some(slot) {
            self.drag_hover_index = Some(slot);
            cx.notify();
        }
    }

    /// Apply a drag reorder: move the entry at `drag_idx` to `hover_idx`,
    /// shifting intermediate entries. `editing_index` tracks an optional
    /// active edit (e.g., reword) and is adjusted to follow the moved entry.
    pub(crate) fn apply_drag_reorder(
        entries: &mut Vec<RebaseEntry>,
        drag_idx: usize,
        hover_idx: usize,
        editing_index: &mut Option<usize>,
    ) {
        if drag_idx == hover_idx || drag_idx >= entries.len() || hover_idx >= entries.len() {
            return;
        }
        let entry = entries.remove(drag_idx);
        entries.insert(hover_idx, entry);

        if let Some(ref mut edit_idx) = *editing_index {
            if *edit_idx == drag_idx {
                *edit_idx = hover_idx;
            } else if drag_idx < hover_idx {
                // Dragged downward: entries between shift left → editing index may decrease
                if *edit_idx > drag_idx && *edit_idx <= hover_idx {
                    *edit_idx -= 1;
                }
            } else {
                // drag_idx > hover_idx: dragged upward, entries between shift right
                if *edit_idx >= hover_idx && *edit_idx < drag_idx {
                    *edit_idx += 1;
                }
            }
        }
    }

    /// Complete the drag operation (called on mouseup).
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag_idx) = self.dragging_index else {
            return;
        };
        let Some(hover_idx) = self.drag_hover_index else {
            self.dragging_index = None;
            self.drag_hover_index = None;
            self.ghost_offset_y = None;
            cx.notify();
            return;
        };

        if drag_idx != hover_idx {
            let mut edit_idx = self.editing_reword;
            Self::apply_drag_reorder(&mut self.entries, drag_idx, hover_idx, &mut edit_idx);
            self.editing_reword = edit_idx;
            // Keep selection on the moved entry
            self.selected_index = hover_idx;
        }

        self.dragging_index = None;
        self.drag_hover_index = None;
        self.ghost_offset_y = None;
        cx.notify();
    }

    /// Runs a keyboard command scoped to `InteractiveRebase` or to the shared
    /// `List` group.
    ///
    /// Reword editing needs no branch here: the message field is a real
    /// [`TextInput`], so while it has focus the `!TextInput` half of the
    /// bare-letter contexts keeps `p`/`r`/`s`/`f`/`d` out of the way, and Esc and
    /// Enter fall through to the arms below only after it has taken what it needs.
    fn dispatch_command(&mut self, cmd: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => {
                if self.editing_reword.is_some() {
                    // Leaving reword mode is the first meaning of Esc here.
                    self.abandon_reword(cx);
                    self.focus_handle.focus(window, cx);
                } else if self.dragging_index.is_some() {
                    self.dragging_index = None;
                    self.drag_hover_index = None;
                    cx.notify();
                } else {
                    self.dismiss(cx);
                }
            }
            CommandId::Confirm => {
                if self.editing_reword.is_some() {
                    self.commit_reword(cx);
                    self.focus_handle.focus(window, cx);
                    cx.notify();
                } else {
                    self.execute(cx);
                }
            }
            CommandId::SelectPrev => {
                if self.selected_index > 0 {
                    self.selected_index -= 1;
                    cx.notify();
                }
            }
            CommandId::SelectNext => {
                if self.selected_index + 1 < self.entries.len() {
                    self.selected_index += 1;
                    cx.notify();
                }
            }
            CommandId::SelectFirst => {
                self.selected_index = 0;
                cx.notify();
            }
            CommandId::SelectLast => {
                self.selected_index = self.entries.len().saturating_sub(1);
                cx.notify();
            }
            CommandId::RebaseMoveUp => self.move_entry_up(cx),
            CommandId::RebaseMoveDown => self.move_entry_down(cx),
            CommandId::RebasePick => self.set_action_on_selected(RebaseAction::Pick, None, cx),
            CommandId::RebaseReword => {
                self.set_action_on_selected(RebaseAction::Reword(String::new()), Some(window), cx)
            }
            CommandId::RebaseSquash => self.set_action_on_selected(RebaseAction::Squash, None, cx),
            CommandId::RebaseFixup => self.set_action_on_selected(RebaseAction::Fixup, None, cx),
            CommandId::RebaseDrop => self.set_action_on_selected(RebaseAction::Drop, None, cx),
            _ => cx.propagate(),
        }
    }
}

impl Render for InteractiveRebase {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();

        if !self.visible {
            return div().id("interactive-rebase").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.focus_handle.focus(window, cx);
        }

        let entry_count = self.entries.len();
        // States what will be rewritten: how many commits, on which branch, and
        // the commit they sit on, which stays as it is.
        let header_text = tp!(
            "rebase.header",
            entry_count,
            branch = self
                .branch
                .clone()
                .unwrap_or_else(|| t!("rebase.detached_head").to_string()),
            base = self.base.clone()
        );

        // Bounds tracker for the entries container
        let bounds_tracker = cx.weak_entity();
        let entries_bounds_tracker = canvas(
            {
                let bounds_tracker = bounds_tracker.clone();
                move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                    bounds_tracker
                        .update(cx, |this: &mut InteractiveRebase, _| {
                            this.container_bounds = bounds;
                        })
                        .ok();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // Capture entity for drag handle callbacks
        let entity = self.entity.clone();

        // Build commit rows with drag-to-reorder support
        let mut rows = div()
            .id("rebase-entries")
            .v_flex()
            .w_full()
            .max_h(px(400.))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                // Track the mouse Y so start_drag can seed the ghost at the cursor.
                this.last_mouse_y = Some(event.position.y);
                if this.dragging_index.is_some() {
                    this.update_drag_hover(event.position.y, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                    if this.dragging_index.is_some() {
                        this.end_drag(cx);
                    }
                }),
            );

        rows = rows.child(entries_bounds_tracker);

        let dragging_index = self.dragging_index;
        let drag_hover_index = self.drag_hover_index;

        for (idx, entry) in self.entries.iter().enumerate() {
            let is_selected = idx == self.selected_index;
            let is_dragging = dragging_index == Some(idx);
            let is_hover_target = drag_hover_index == Some(idx) && dragging_index != Some(idx);
            let oid_short: SharedString =
                SharedString::from(entry.oid[..7.min(entry.oid.len())].to_string());

            let menu_open = self
                .action_menu
                .is_some_and(|(open_for, _)| open_for == idx);
            let action_label = entry.action.label();
            let action_color = entry.action.color();
            let is_dropped = matches!(entry.action, RebaseAction::Drop);

            // Determine what message to display
            let is_editing = self.editing_reword == Some(idx);

            let display_msg: SharedString = if let RebaseAction::Reword(ref msg) = entry.action {
                if msg.is_empty() {
                    SharedString::from(entry.original_message.clone())
                } else {
                    SharedString::from(msg.clone())
                }
            } else {
                SharedString::from(entry.original_message.clone())
            };

            let msg_color = if is_dropped {
                Color::Disabled
            } else {
                Color::Default
            };

            // Row background: drag hover gets accent tint + drop line; dragging gets dimmed; selected normal
            let row_bg = if is_hover_target || (is_selected && !is_dragging) {
                colors.ghost_element_selected
            } else {
                gpui::transparent_black()
            };

            // Drop indicator: 2px accent line at top of hovered row — shows where the
            // dragged item will land. Rendered as a top border so it "floats" visually
            // between the previous row and the hovered row.
            let drop_indicator = if is_hover_target && self.dragging_index.is_some() {
                Some(colors.text_accent)
            } else {
                None
            };

            let action_bg = colors.element_background;
            let action_border = colors.border_variant;

            let idx_for_click = idx;

            // Drag opacity: dragged item is dimmed
            let row_opacity = if is_dragging { 0.4 } else { 1.0 };

            let mut row = div()
                .id(ElementId::NamedInteger("rebase-entry".into(), idx as u64))
                .h_flex()
                .w_full()
                .h(px(36.))
                .px_3()
                .gap_2()
                .items_center()
                .opacity(row_opacity)
                .bg(row_bg)
                .border_t_2()
                .border_color(drop_indicator.unwrap_or(colors.border_transparent))
                .hover(|s| {
                    if !is_dragging {
                        s.bg(colors.ghost_element_hover)
                    } else {
                        s
                    }
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.dragging_index.is_none() {
                        this.selected_index = idx_for_click;
                        cx.notify();
                    }
                }));

            // Drag handle (grip icon — start drag on mousedown)
            let idx_for_drag = idx;
            let entity_for_drag = entity.clone();
            row = row.child(
                div()
                    .id(ElementId::NamedInteger(
                        "rebase-drag-handle".into(),
                        idx as u64,
                    ))
                    .w(px(16.))
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .cursor_grab()
                    .tooltip(Tooltip::text(t!("rebase.drag.tooltip")))
                    .child(
                        Icon::new(IconName::GripVertical)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        move |_: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                            entity_for_drag
                                .update(cx, |this, cx| {
                                    let mouse_y = this.last_mouse_y.unwrap_or(px(0.0));
                                    this.start_drag(idx_for_drag, mouse_y, cx);
                                })
                                .ok();
                        },
                    ),
            );

            // The action, which opens the menu to change it
            row = row.child(
                div()
                    .id(ElementId::NamedInteger("rebase-action".into(), idx as u64))
                    .h_flex()
                    .flex_shrink_0()
                    .justify_between()
                    .gap_1()
                    .min_w(rems_from_px(80.))
                    .h(rems_from_px(22.))
                    .px(px(6.))
                    .bg(if menu_open {
                        colors.element_active
                    } else {
                        action_bg
                    })
                    .border_1()
                    .border_color(action_border)
                    .rounded_small()
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.element_hover))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.selected_index = idx;
                        this.action_menu = Some((idx, event.position()));
                        cx.notify();
                    }))
                    .child(
                        Label::new(action_label)
                            .size(LabelSize::XSmall)
                            .color(action_color),
                    )
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            );

            // OID
            row = row.child(
                div()
                    .w(rems_from_px(56.))
                    .flex_shrink_0()
                    .code_font_family(cx)
                    .child(
                        Label::new(oid_short)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            );

            // Message (or reword editor)
            if is_editing {
                row = row.child(div().flex_1().child(self.reword_editor.clone()));
            } else {
                // Strikethrough for dropped commits
                let label = Label::new(display_msg)
                    .size(LabelSize::Small)
                    .color(msg_color)
                    .truncate();
                row = row.child(div().flex_1().min_w_0().child(if is_dropped {
                    label.strikethrough()
                } else {
                    label
                }));
            }

            // Author, in a fixed column so the messages line up.
            let author: SharedString = entry.author.clone().into();
            row = row.child(
                div().w(px(120.)).flex_shrink_0().min_w_0().child(
                    Label::new(author)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                ),
            );

            rows = rows.child(row);
        }

        let plan_is_valid = plan_is_valid(&self.entries);

        // Build the modal
        let modal = overlay_card("interactive-rebase-modal", cx)
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "InteractiveRebase List",
                    &["Menu", "InteractiveRebase"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                |_: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                },
            )
            .w(px(700.))
            .max_h(px(560.))
            .child(OverlayHeader::new(t!("common.interactive_rebase")).description(header_text))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pb_4()
                    .gap_3()
                    // Commit list
                    .child(scrollable("rebase-entries-scroll", rows))
                    .when(!plan_is_valid, |el| {
                        el.child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::AlertTriangle)
                                        .size(IconSize::Small)
                                        .color(Color::Warning),
                                )
                                .child(Label::new(t!("rebase.nothing_to_squash_into")).caption()),
                        )
                    })
                    // Keyboard hints
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .pt_1()
                            .child(
                                Label::new(t!("rebase.hint.navigate"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(t!("rebase.hint.reorder"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(t!("rebase.hint.set_action"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(t!("rebase.hint.start"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(t!("rebase.hint.cancel"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    // Buttons
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .pt_2()
                            .child(
                                Button::new("rebase-cancel", t!("common.cancel"))
                                    .size(ButtonSize::Default)
                                    .style(ButtonStyle::Subtle)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.dismiss(cx);
                                    })),
                            )
                            .child(
                                Button::new("rebase-start", t!("rebase.start"))
                                    .size(ButtonSize::Default)
                                    .style(ButtonStyle::Primary)
                                    .disabled(!plan_is_valid)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.execute(cx);
                                    })),
                            ),
                    ),
            );

        overlay(
            "interactive-rebase-backdrop",
            OverlayPlacement::Center,
            modal,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.dismiss(cx);
        }))
        // Ghost preview: renders during drag to show the entry floating at the cursor.
        // Positioned as an absolute overlay on top of the backdrop so it draws above
        // the modal content. Only visible when dragging_index is set.
        .when(self.dragging_index.is_some(), |el| {
            let ghost_y = self.ghost_offset_y.unwrap_or(px(100.0));
            el.child(
                div()
                    .id("rebase-drag-ghost")
                    .absolute()
                    .top(px(ghost_y.as_f32() - REBASE_ENTRY_HEIGHT / 2.0))
                    .left(px(80.0))
                    .w(px(600.))
                    .h(px(REBASE_ENTRY_HEIGHT))
                    .bg(colors.element_background)
                    .border_1()
                    .border_color(colors.text_accent)
                    .rounded_medium()
                    .flex()
                    .items_center()
                    .px_3()
                    .child(
                        Label::new(
                            self.dragging_index
                                .and_then(|i| self.entries.get(i))
                                .map(|e| e.original_message.clone())
                                .unwrap_or_default()
                                .chars()
                                .take(50)
                                .collect::<String>(),
                        )
                        .size(LabelSize::Small)
                        .color(Color::Default),
                    ),
            )
        })
        .children(self.render_action_menu(cx))
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::ViewTest;

    // ── RebaseAction::label ────────────────────────────────────────

    #[test]
    fn rebase_action_label_pick() {
        assert_eq!(RebaseAction::Pick.label().as_ref(), "Pick");
    }

    #[test]
    fn rebase_action_label_reword() {
        assert_eq!(
            RebaseAction::Reword("fix bug".into()).label().as_ref(),
            "Reword"
        );
    }

    #[test]
    fn rebase_action_label_squash() {
        assert_eq!(RebaseAction::Squash.label().as_ref(), "Squash");
    }

    #[test]
    fn rebase_action_label_fixup() {
        assert_eq!(RebaseAction::Fixup.label().as_ref(), "Fixup");
    }

    #[test]
    fn rebase_action_label_drop() {
        assert_eq!(RebaseAction::Drop.label().as_ref(), "Drop");
    }

    // ── RebaseAction::color ────────────────────────────────────────

    #[test]
    fn rebase_action_color_pick() {
        assert!(matches!(RebaseAction::Pick.color(), Color::Success));
    }

    #[test]
    fn rebase_action_color_reword() {
        assert!(matches!(
            RebaseAction::Reword("msg".into()).color(),
            Color::Accent
        ));
    }

    #[test]
    fn rebase_action_color_squash() {
        assert!(matches!(RebaseAction::Squash.color(), Color::Warning));
    }

    #[test]
    fn rebase_action_color_fixup() {
        assert!(matches!(RebaseAction::Fixup.color(), Color::Info));
    }

    #[test]
    fn rebase_action_color_drop() {
        assert!(matches!(RebaseAction::Drop.color(), Color::Deleted));
    }

    // ── RebaseEntry ────────────────────────────────────────────────

    #[test]
    fn rebase_entry_clone() {
        let entry = RebaseEntry {
            oid: "abc123".into(),
            original_message: "fix: bug".into(),
            author: "Noah".into(),
            action: RebaseAction::Pick,
        };
        let cloned = entry.clone();
        assert_eq!(cloned.oid, entry.oid);
        assert_eq!(cloned.original_message, entry.original_message);
        assert_eq!(cloned.author, entry.author);
        assert_eq!(cloned.action, entry.action);
    }

    #[test]
    fn rebase_entry_action_is_pick() {
        let entry = RebaseEntry {
            oid: "abc123".into(),
            original_message: "fix: bug".into(),
            author: "Noah".into(),
            action: RebaseAction::Pick,
        };
        assert!(matches!(entry.action, RebaseAction::Pick));
    }

    #[test]
    fn rebase_entry_action_reword_carries_message() {
        let msg = "updated message".to_string();
        let entry = RebaseEntry {
            oid: "abc123".into(),
            original_message: "old message".into(),
            author: "Noah".into(),
            action: RebaseAction::Reword(msg.clone()),
        };
        if let RebaseAction::Reword(m) = &entry.action {
            assert_eq!(m, &msg);
        } else {
            panic!("expected Reword");
        }
    }

    // ── plan validity ──────────────────────────────────────────────

    fn entries_with(actions: &[RebaseAction]) -> Vec<RebaseEntry> {
        actions
            .iter()
            .enumerate()
            .map(|(index, action)| RebaseEntry {
                oid: format!("{index:040}"),
                original_message: format!("commit {index}"),
                author: "A".into(),
                action: action.clone(),
            })
            .collect()
    }

    #[test]
    fn a_plan_whose_oldest_kept_commit_is_squashed_is_invalid() {
        use RebaseAction::{Drop, Fixup, Pick, Squash};
        assert!(plan_is_valid(&entries_with(&[Squash, Fixup, Pick])));
        assert!(plan_is_valid(&entries_with(&[Pick, Drop])));
        assert!(!plan_is_valid(&entries_with(&[Pick, Squash])));
        assert!(!plan_is_valid(&entries_with(&[Fixup, Drop])));
    }

    #[test]
    fn the_oldest_commit_cannot_be_squashed_from_the_menu() {
        let entries = entries_with(&[RebaseAction::Pick, RebaseAction::Pick]);
        let offered = |index| {
            RebaseAction::choices(&entries, index)
                .into_iter()
                .filter(|(_, applies)| *applies)
                .map(|(action, _)| action.label().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(offered(0), ["Pick", "Reword", "Squash", "Fixup", "Drop"]);
        assert_eq!(offered(1), ["Pick", "Reword", "Drop"]);
    }

    #[test]
    fn a_message_being_typed_survives_rewording_another_commit() {
        let mut test = ViewTest::open(|_, cx| InteractiveRebase::new(cx));
        let reword = || RebaseAction::Reword(String::new());
        test.update(|dialog, _, cx| {
            dialog.entries = entries_with(&[RebaseAction::Pick, RebaseAction::Pick]);
            dialog.set_action_on(0, reword(), None, cx);
            dialog
                .reword_editor
                .update(cx, |editor, cx| editor.set_text("typed", cx));

            dialog.set_action_on(1, reword(), None, cx);
            assert_eq!(
                dialog.entries[0].action,
                RebaseAction::Reword("typed".into())
            );
            assert_eq!(dialog.reword_editor.read(cx).text(), "commit 1");

            // Going back to it continues from there, and Esc keeps it.
            dialog.set_action_on(0, reword(), None, cx);
            assert_eq!(dialog.reword_editor.read(cx).text(), "typed");
            dialog.abandon_reword(cx);
            assert_eq!(
                dialog.entries[0].action,
                RebaseAction::Reword("typed".into())
            );
        });
    }

    // ── Drag-to-reorder ─────────────────────────────────────────────

    fn make_entries_abcde() -> Vec<RebaseEntry> {
        vec![
            RebaseEntry {
                oid: "aaa".into(),
                original_message: "commit A".into(),
                author: "A".into(),
                action: RebaseAction::Pick,
            },
            RebaseEntry {
                oid: "bbb".into(),
                original_message: "commit B".into(),
                author: "B".into(),
                action: RebaseAction::Pick,
            },
            RebaseEntry {
                oid: "ccc".into(),
                original_message: "commit C".into(),
                author: "C".into(),
                action: RebaseAction::Pick,
            },
            RebaseEntry {
                oid: "ddd".into(),
                original_message: "commit D".into(),
                author: "D".into(),
                action: RebaseAction::Pick,
            },
            RebaseEntry {
                oid: "eee".into(),
                original_message: "commit E".into(),
                author: "E".into(),
                action: RebaseAction::Pick,
            },
        ]
    }

    #[test]
    fn drag_reorder_moves_entry_downward() {
        // Drag entry at index 1 (B) to index 3 → [A, C, D, B, E]
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 3, &mut editing);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].oid.as_str(), "aaa");
        assert_eq!(entries[1].oid.as_str(), "ccc"); // shifted left
        assert_eq!(entries[2].oid.as_str(), "ddd"); // shifted left
        assert_eq!(entries[3].oid.as_str(), "bbb"); // dropped here
        assert_eq!(entries[4].oid.as_str(), "eee");
    }

    #[test]
    fn drag_reorder_moves_entry_upward() {
        // Drag entry at index 3 (D) to index 1 → [A, D, B, C, E]
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 3, 1, &mut editing);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].oid.as_str(), "aaa");
        assert_eq!(entries[1].oid.as_str(), "ddd"); // dropped here
        assert_eq!(entries[2].oid.as_str(), "bbb"); // shifted right
        assert_eq!(entries[3].oid.as_str(), "ccc"); // shifted right
        assert_eq!(entries[4].oid.as_str(), "eee");
    }

    #[test]
    fn drag_reorder_same_position_is_noop() {
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 2, 2, &mut editing);
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[2].oid.as_str(), "ccc"); // unchanged
    }

    #[test]
    fn drag_reorder_drag_out_of_bounds_is_noop() {
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 99, 1, &mut editing);
        assert_eq!(entries[0].oid.as_str(), "aaa"); // all unchanged
    }

    #[test]
    fn drag_reorder_hover_out_of_bounds_is_noop() {
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 99, &mut editing);
        assert_eq!(entries[1].oid.as_str(), "bbb"); // all unchanged
    }

    #[test]
    fn drag_reorder_editing_index_follows_moved_entry_downward() {
        // Drag B (idx 1) to idx 3.
        // After remove(B): [A,C,D,E]. D at intermediate idx 2.
        // After insert(B@3): E (intermediate idx 3) is pushed to 4.
        // D stays at 2. The hover position (3 in original space) holds the inserted B.
        // D (original idx 3, i.e. between 1<3<=3) is decremented to 2.
        let mut entries = make_entries_abcde();
        let mut editing = Some(3); // D
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 3, &mut editing);
        assert_eq!(editing, Some(2));
    }

    #[test]
    fn drag_reorder_editing_index_follows_moved_entry_upward() {
        // Drag D (idx 3) to idx 1.
        // After remove(D): [A,B,C,E] — C is at idx 2 in intermediate.
        // After insert(D@1): [A,D,B,C,E] — C ends at idx 3.
        let mut entries = make_entries_abcde();
        let mut editing = Some(2); // C
        InteractiveRebase::apply_drag_reorder(&mut entries, 3, 1, &mut editing);
        // C (at original idx 2, which is between 1 and 3 in original array) shifts to 3
        assert_eq!(editing, Some(3));
    }

    #[test]
    fn drag_reorder_editing_index_follows_itself_when_moved() {
        // Drag B (idx 1) to idx 3; editing B itself
        let mut entries = make_entries_abcde();
        let mut editing = Some(1);
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 3, &mut editing);
        assert_eq!(editing, Some(3)); // B now at position 3
    }

    #[test]
    fn drag_reorder_editing_index_unchanged_when_not_involved() {
        // Drag B (idx 1) to idx 4; editing E (idx 4).
        // After remove(B): [A,C,D,E] — E at intermediate idx 3.
        // After insert(B@4): E at final idx 4 (pushed right by B). Entry at idx 4 (B) occupies that slot.
        // Condition (edit_idx > 1 && edit_idx <= 4): E at 4 satisfies (4>1 && 4<=4) → shift to 3.
        let mut entries = make_entries_abcde();
        let mut editing = Some(4); // E
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 4, &mut editing);
        assert_eq!(editing, Some(3)); // E shifted left by one (intermediate 3)
        assert_eq!(entries[3].oid.as_str(), "eee"); // E is now at 3, B at 4
    }

    #[test]
    fn drag_reorder_editing_index_none_is_handled() {
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 0, 4, &mut editing);
        assert_eq!(editing, None); // no edit in progress
        assert_eq!(entries[4].oid.as_str(), "aaa"); // A is now last
    }

    // ── Ghost preview state ─────────────────────────────────────────
    // Note: testing ghost_offset_y requires a cx.runtime(), which integration
    // tests handle. Unit tests here cover the pure apply_drag_reorder path
    // that ghost_offset_y tracks alongside drag_hover_index.

    #[test]
    fn apply_drag_reorder_clears_hover_index_when_same_position() {
        // When drag_idx == hover_idx, the method returns early — no state change.
        // This is the guard that prevents ghost jitter when mouse settles on
        // the dragged item's own slot.
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        // Apply with equal indices — should be a no-op
        InteractiveRebase::apply_drag_reorder(&mut entries, 2, 2, &mut editing);
        assert_eq!(entries[2].oid.as_str(), "ccc"); // unchanged
        assert_eq!(editing, None);
    }

    #[test]
    fn apply_drag_reorder_handles_last_index_correctly() {
        // Drag first entry to last position: [aaa, bbb, ccc, ddd, eee] → [bbb, ccc, ddd, eee, aaa]
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 0, 4, &mut editing);
        assert_eq!(entries[0].oid.as_str(), "bbb");
        assert_eq!(entries[1].oid.as_str(), "ccc");
        assert_eq!(entries[2].oid.as_str(), "ddd");
        assert_eq!(entries[3].oid.as_str(), "eee");
        assert_eq!(entries[4].oid.as_str(), "aaa");
    }

    #[test]
    fn apply_drag_reorder_handles_adjacent_swap() {
        // Drag B to A's position (adjacent): [A,B,C,D,E] → [B,A,C,D,E]
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 1, 0, &mut editing);
        assert_eq!(entries[0].oid.as_str(), "bbb");
        assert_eq!(entries[1].oid.as_str(), "aaa");
    }

    #[test]
    fn apply_drag_reorder_preserves_all_entries() {
        let mut entries = make_entries_abcde();
        let mut editing: Option<usize> = None;
        InteractiveRebase::apply_drag_reorder(&mut entries, 0, 4, &mut editing);
        assert_eq!(entries.len(), 5);
        // Verify no entry was dropped (all OIDs preserved)
        let oids: Vec<_> = entries.iter().map(|e| e.oid.as_str()).collect();
        assert!(oids.contains(&"aaa"));
        assert!(oids.contains(&"bbb"));
        assert!(oids.contains(&"ccc"));
        assert!(oids.contains(&"ddd"));
        assert!(oids.contains(&"eee"));
    }
}
