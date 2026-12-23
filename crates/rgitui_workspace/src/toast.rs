use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{div, px, AnimationExt, ClipboardItem, Context, ElementId, Render, WeakEntity, Window};
use rgitui_i18n::t;
use rgitui_theme::motion;
use rgitui_ui::{EnterFrom, MotionDuration, MotionEasing, MotionExt, Toast};

pub use rgitui_ui::ToastLevel as ToastKind;

/// The most toasts on screen at once; a new one pushes out the oldest.
const MAX_TOASTS: usize = 3;

/// How often an expired toast under the pointer checks whether it may go.
const HOVER_RECHECK: Duration = Duration::from_millis(500);

/// What a toast's button does.
#[derive(Clone)]
enum ToastAction {
    /// Supplied by the caller, e.g. `[Open Settings]` or `[Retry]`.
    Custom(String, Rc<rgitui_ui::ClickHandler>),
    /// Copies the message. Offered on errors that carry no other action, so a
    /// long git error can be pasted into a search or an issue instead of
    /// retyped from a toast.
    CopyMessage,
}

/// The least time a toast with a button stays. Three seconds are enough to read
/// "Created commit a1b2c3d", not to decide to undo it.
const ACTION_TOAST_MIN: Duration = Duration::from_secs(10);

/// Internal state for a single active toast.
struct ToastEntry {
    id: usize,
    message: String,
    kind: ToastKind,
    action: Option<ToastAction>,
    /// Set when the toast timed out: it fades for [`EXIT_DURATION`] and is
    /// then removed. A toast the user dismisses goes at once instead, so a
    /// click is never answered with something lingering under the pointer.
    leaving: bool,
}

/// How long a timed-out toast takes to fade away.
const EXIT_DURATION: MotionDuration = MotionDuration::Fast;

/// The button an entry gets, given the action the caller supplied.
fn action_for(kind: ToastKind, custom: Option<ToastAction>) -> Option<ToastAction> {
    match (custom, kind) {
        (Some(action), _) => Some(action),
        (None, ToastKind::Error) => Some(ToastAction::CopyMessage),
        (None, _) => None,
    }
}

/// How long a toast stays before it leaves by itself. `None` when it does not.
fn stays_for(kind: ToastKind, action: Option<&ToastAction>) -> Option<Duration> {
    let stays = kind.auto_dismiss_after()?;
    Some(match action {
        Some(ToastAction::Custom(..)) => stays.max(ACTION_TOAST_MIN),
        _ => stays,
    })
}

/// Adds `entry` to the stack, newest last.
///
/// The same message again — a retried fetch failing the same way — replaces
/// the one on screen instead of stacking a copy above it, and past
/// [`MAX_TOASTS`] the oldest goes.
fn insert_entry(toasts: &mut Vec<ToastEntry>, entry: ToastEntry) {
    toasts.retain(|toast| !(toast.message == entry.message && toast.kind == entry.kind));
    toasts.push(entry);
    if toasts.len() > MAX_TOASTS {
        toasts.drain(..toasts.len() - MAX_TOASTS);
    }
}

/// Manages a stack of transient toast notifications.
pub struct ToastLayer {
    toasts: Vec<ToastEntry>,
    next_id: usize,
    /// The toast under the pointer. It does not expire while hovered, so a
    /// message the user is reading, or a button they are reaching for, does
    /// not vanish under them.
    hovered: Option<usize>,
}

impl ToastLayer {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            toasts: Vec::new(),
            next_id: 0,
            hovered: None,
        }
    }

    /// Show a new toast notification.
    ///
    /// How long it stays is decided by its level: an error is sticky, because
    /// one hardcoded three-second timeout meant errors vanished before they
    /// could be read. Returns the id to [dismiss](Self::dismiss_toast) it by.
    pub fn show_toast(
        &mut self,
        message: impl Into<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) -> usize {
        self.push(message.into(), kind, None, cx)
    }

    /// Show a toast carrying a single action. Returns the id to
    /// [dismiss](Self::dismiss_toast) it by once the action is out of date.
    pub fn show_toast_with_action(
        &mut self,
        message: impl Into<String>,
        kind: ToastKind,
        action_label: impl Into<String>,
        on_action: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> usize {
        let action = ToastAction::Custom(
            action_label.into(),
            Rc::new(Box::new(on_action) as rgitui_ui::ClickHandler),
        );
        self.push(message.into(), kind, Some(action), cx)
    }

    fn push(
        &mut self,
        message: String,
        kind: ToastKind,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let stays = stays_for(kind, action.as_ref());
        insert_entry(
            &mut self.toasts,
            ToastEntry {
                id,
                message,
                kind,
                action: action_for(kind, action),
                leaving: false,
            },
        );
        // Making room may have removed the toast under the pointer, which
        // then never reports the pointer leaving.
        if self
            .hovered
            .is_some_and(|hovered| !self.toasts.iter().any(|toast| toast.id == hovered))
        {
            self.hovered = None;
        }

        if let Some(after) = stays {
            cx.spawn(
                async move |this: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                    cx.background_executor().timer(after).await;
                    loop {
                        let hovered = this
                            .update(cx, |this, cx| {
                                if this.hovered == Some(id) {
                                    return true;
                                }
                                this.expire_toast(id, cx);
                                false
                            })
                            .unwrap_or(false);
                        if !hovered {
                            break;
                        }
                        cx.background_executor().timer(HOVER_RECHECK).await;
                    }
                },
            )
            .detach();
        }

        cx.notify();
        id
    }

    /// Starts a timed-out toast's exit and removes it once the fade is over.
    fn expire_toast(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.toasts.iter_mut().find(|toast| toast.id == id) else {
            return;
        };
        entry.leaving = true;
        cx.notify();
        cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                cx.background_executor()
                    .timer(EXIT_DURATION.duration())
                    .await;
                this.update(cx, |this, cx| this.dismiss_toast(id, cx)).ok();
            },
        )
        .detach();
    }

    pub fn dismiss_toast(&mut self, id: usize, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        cx.notify();
    }
}

impl Render for ToastLayer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.toasts.is_empty() {
            return div().into_any_element();
        }

        // Bottom centre, above the status bar: clear of the commit button and
        // the panel controls in the corners.
        let mut stack = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(40.))
            .flex()
            .flex_col()
            .items_center()
            .gap_1p5();

        for entry in &self.toasts {
            let toast_id = entry.id;
            let entity = cx.entity().downgrade();

            let mut toast = Toast::new(
                ElementId::NamedInteger("toast".into(), toast_id as u64),
                entry.message.clone(),
                entry.kind,
            )
            .on_dismiss({
                let entity = entity.clone();
                move |_, _, cx| {
                    entity
                        .update(cx, |this, cx| this.dismiss_toast(toast_id, cx))
                        .ok();
                }
            });

            let action: Option<(String, Rc<rgitui_ui::ClickHandler>)> =
                entry.action.as_ref().map(|action| match action {
                    ToastAction::Custom(label, handler) => (label.clone(), handler.clone()),
                    ToastAction::CopyMessage => {
                        let message = entry.message.clone();
                        let copy: rgitui_ui::ClickHandler = Box::new(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(message.clone()));
                        });
                        (t!("toast.copy").to_string(), Rc::new(copy))
                    }
                });
            if let Some((label, handler)) = action {
                let dismiss_entity = entity.clone();
                toast = toast.action(label, move |event, window, cx| {
                    handler(event, window, cx);
                    // Acting on a toast is also dismissing it; leaving it on
                    // screen would invite a second, now-pointless click.
                    dismiss_entity
                        .update(cx, |this, cx| this.dismiss_toast(toast_id, cx))
                        .ok();
                });
            }

            let row = div()
                .id(ElementId::NamedInteger("toast-row".into(), toast_id as u64))
                .w(px(440.))
                .max_w(gpui::relative(0.9))
                .on_hover(move |hovered, _, cx| {
                    entity
                        .update(cx, |this, _| {
                            if *hovered {
                                this.hovered = Some(toast_id);
                            } else if this.hovered == Some(toast_id) {
                                this.hovered = None;
                            }
                        })
                        .ok();
                })
                .child(toast);

            // A toast rises into place from the status bar it sits above,
            // and one that timed out fades rather than blinking away. Each
            // animation is keyed by the toast, so it runs once per toast.
            stack = if entry.leaving {
                stack.child(row.with_animation(
                    ElementId::NamedInteger("toast-exit".into(), toast_id as u64),
                    motion::animation(EXIT_DURATION, MotionEasing::Exit),
                    |row, delta| row.opacity(1.0 - delta),
                ))
            } else {
                stack.child(row.enter_from(
                    ElementId::NamedInteger("toast-entrance".into(), toast_id as u64),
                    EnterFrom::Below,
                ))
            };
        }

        stack.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_theme::Color;
    use rgitui_ui::IconName;

    /// Repeating a message replaces the toast on screen rather than stacking a
    /// second copy, and the stack never grows past its cap.
    #[test]
    fn a_repeated_message_replaces_its_toast() {
        let mut toasts: Vec<ToastEntry> = Vec::new();
        insert_entry(&mut toasts, entry(0, "same", ToastKind::Error));
        insert_entry(&mut toasts, entry(1, "same", ToastKind::Error));
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].id, 1);

        for id in 2..8 {
            insert_entry(
                &mut toasts,
                entry(id, &format!("message {id}"), ToastKind::Info),
            );
        }
        let ids: Vec<usize> = toasts.iter().map(|toast| toast.id).collect();
        assert_eq!(ids, vec![5, 6, 7]);
    }

    #[test]
    fn a_toast_with_a_button_stays_long_enough_to_press_it() {
        let undo = || ToastAction::Custom("Undo".into(), Rc::new(Box::new(|_, _, _| {})));
        assert_eq!(
            stays_for(ToastKind::Success, Some(&undo())),
            Some(ACTION_TOAST_MIN)
        );
        assert_eq!(
            stays_for(ToastKind::Success, None),
            ToastKind::Success.auto_dismiss_after()
        );
        assert_eq!(stays_for(ToastKind::Error, Some(&undo())), None);
    }

    fn entry(id: usize, message: &str, kind: ToastKind) -> ToastEntry {
        ToastEntry {
            id,
            message: message.to_string(),
            kind,
            action: action_for(kind, None),
            leaving: false,
        }
    }

    #[test]
    fn a_toast_entry_carries_its_message_and_level() {
        let success = entry(0, "test message", ToastKind::Success);
        assert_eq!(success.message, "test message");
        assert_eq!(success.kind, ToastKind::Success);
        assert!(success.action.is_none());
        assert!(matches!(
            entry(1, "fatal: could not read from remote", ToastKind::Error).action,
            Some(ToastAction::CopyMessage)
        ));

        assert_eq!(
            entry(1, "error occurred", ToastKind::Error).kind,
            ToastKind::Error
        );
    }

    /// A three-second timeout on every level meant errors vanished before
    /// they could be read, and a "Generating..." notice expired mid-operation
    /// on a tool-calling generation that runs 30s or more.
    #[test]
    fn errors_stay_until_dismissed_while_lesser_levels_expire() {
        assert_eq!(ToastKind::Error.auto_dismiss_after(), None);
        assert_eq!(
            ToastKind::Warning.auto_dismiss_after(),
            Some(std::time::Duration::from_secs(6))
        );
        assert_eq!(
            ToastKind::Info.auto_dismiss_after(),
            Some(std::time::Duration::from_secs(3))
        );
        assert_eq!(
            ToastKind::Success.auto_dismiss_after(),
            Some(std::time::Duration::from_secs(3))
        );
    }

    #[test]
    fn a_warning_lingers_longer_than_an_info() {
        let warning = ToastKind::Warning.auto_dismiss_after().unwrap();
        let info = ToastKind::Info.auto_dismiss_after().unwrap();
        assert!(warning > info);
    }

    #[test]
    fn every_level_maps_to_a_distinct_colour_and_icon() {
        assert_eq!(ToastKind::Success.color(), Color::Success);
        assert_eq!(ToastKind::Error.color(), Color::Error);
        assert_eq!(ToastKind::Warning.color(), Color::Warning);
        assert_eq!(ToastKind::Info.color(), Color::Info);

        assert_eq!(ToastKind::Success.icon(), IconName::CheckCircle);
        assert_eq!(ToastKind::Error.icon(), IconName::XCircle);
        assert_eq!(ToastKind::Warning.icon(), IconName::AlertTriangle);
        assert_eq!(ToastKind::Info.icon(), IconName::Info);
    }
}
