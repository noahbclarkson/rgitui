//! Reusable entrance animations built on the motion tokens in
//! [`rgitui_theme::motion`].
//!
//! Use these instead of calling `with_animation` with literal durations, so
//! every surface enters the same way and the "Reduce motion" setting (gpui's
//! [`gpui::App::reduce_motion`]) turns them all off at once.
//!
//! There are deliberately no exit helpers. gpui drops an element the frame
//! its owner stops rendering it, and keeping a dismissed surface alive to fade
//! it out would leave it over the content the user is reaching for. An owner
//! that wants an exit (a toast timing out) keeps the item in a "leaving" state
//! for [`MotionDuration::Fast`] and renders it with [`exit_opacity`].

use gpui::{px, AnimationElement, AnimationExt, ElementId, IntoElement, Styled};
use rgitui_theme::motion::{self, lerp, ENTER_DISTANCE};
use rgitui_theme::{MotionDuration, MotionEasing};

/// The edge an entering surface arrives from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnterFrom {
    /// Settles downward: a menu or popover that opens below its trigger.
    Above,
    /// Settles upward: a toast at the bottom of the window, a menu that opens
    /// above its trigger, a dialog rising into place.
    Below,
    /// Settles rightward.
    Left,
    /// Settles leftward: something sliding in from the right edge.
    Right,
}

impl EnterFrom {
    /// The `(top, left)` offset in pixels at eased progress `delta`.
    pub fn offset(self, delta: f32) -> (f32, f32) {
        let remaining = lerp(ENTER_DISTANCE, 0.0, delta);
        match self {
            EnterFrom::Above => (-remaining, 0.0),
            EnterFrom::Below => (remaining, 0.0),
            EnterFrom::Left => (0.0, -remaining),
            EnterFrom::Right => (0.0, remaining),
        }
    }
}

/// Entrance animations for any styled element.
///
/// The animation runs once when the element first renders under `id` and
/// restarts only if the element leaves the tree and comes back, so give a
/// surface that can reopen in a different place an id that includes what it
/// is for. Never put one on a row of a virtualised list: every row scrolled
/// into view would animate.
pub trait MotionExt: Styled + IntoElement + Sized + 'static {
    /// Fades the element in over `duration`.
    fn fade_in(self, id: impl Into<ElementId>, duration: MotionDuration) -> AnimationElement<Self> {
        self.with_animation(
            id,
            motion::animation(duration, MotionEasing::Enter),
            |this, delta| this.opacity(delta),
        )
    }

    /// Fades the element in while it settles [`ENTER_DISTANCE`] pixels from
    /// `from`, over [`MotionDuration::Standard`]. For popovers, menus, toasts
    /// and dialogs.
    ///
    /// The nudge is a `top`/`left` inset, which offsets a relatively
    /// positioned element without moving its neighbours. Call it on the card
    /// itself, not on an absolutely positioned wrapper (the inset would
    /// replace the wrapper's own position).
    fn enter_from(self, id: impl Into<ElementId>, from: EnterFrom) -> AnimationElement<Self> {
        self.enter_from_with(id, from, MotionDuration::Standard)
    }

    /// [`MotionExt::enter_from`] with an explicit duration, for small surfaces
    /// near the pointer (menus) that should use [`MotionDuration::Fast`].
    fn enter_from_with(
        self,
        id: impl Into<ElementId>,
        from: EnterFrom,
        duration: MotionDuration,
    ) -> AnimationElement<Self> {
        self.with_animation(
            id,
            motion::animation(duration, MotionEasing::Enter),
            move |this, delta| {
                let (top, left) = from.offset(delta);
                this.opacity(delta).top(px(top)).left(px(left))
            },
        )
    }
}

impl<E: Styled + IntoElement + 'static> MotionExt for E {}

/// Opacity for an item that is leaving: `progress` is how far through its
/// exit it is, from `0.0` (fully shown) to `1.0` (gone).
pub fn exit_opacity(progress: f32) -> f32 {
    1.0 - MotionEasing::Exit.apply(progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_edge_starts_offset_and_ends_in_place() {
        for from in [
            EnterFrom::Above,
            EnterFrom::Below,
            EnterFrom::Left,
            EnterFrom::Right,
        ] {
            let (top, left) = from.offset(0.0);
            assert_eq!(top.abs() + left.abs(), ENTER_DISTANCE, "{from:?}");
            assert_eq!(from.offset(1.0), (0.0, 0.0), "{from:?}");
        }
        assert!(EnterFrom::Above.offset(0.0).0 < 0.0);
        assert!(EnterFrom::Below.offset(0.0).0 > 0.0);
    }

    #[test]
    fn exit_opacity_runs_from_shown_to_gone() {
        assert_eq!(exit_opacity(0.0), 1.0);
        assert!(exit_opacity(1.0).abs() < 1e-6);
        assert!(exit_opacity(0.5) > 0.5, "an exit lingers early, then goes");
    }

    // ── the animation runs, settles and stops drawing ───────────────

    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{div, AnimationExt, Context, IntoElement, ParentElement, Render, Window};
    use rgitui_test_support::ViewTest;

    /// Renders one entering card through the real helper, plus a probe on the
    /// same token animation that records each value it is drawn at.
    struct EnteringCard {
        deltas: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for EnteringCard {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let deltas = self.deltas.clone();
            div()
                .child(div().size_4().enter_from("card", EnterFrom::Below))
                .child(div().with_animation(
                    "probe",
                    motion::animation(MotionDuration::Standard, MotionEasing::Enter),
                    move |probe, delta| {
                        deltas.borrow_mut().push(delta);
                        probe
                    },
                ))
        }
    }

    fn open_card() -> (ViewTest<EnteringCard>, Rc<RefCell<Vec<f32>>>) {
        let deltas = Rc::new(RefCell::new(Vec::new()));
        let view = ViewTest::open({
            let deltas = deltas.clone();
            move |_, _| EnteringCard { deltas }
        });
        (view, deltas)
    }

    /// Delivers the next frame and reports how many frame callbacks were
    /// waiting for it: zero means nothing asked to be drawn again.
    fn next_frame(view: &mut ViewTest<EnteringCard>) -> usize {
        let callbacks = view.update(|_, window, cx| window.simulate_next_frame(cx));
        view.app().run_until_parked();
        callbacks
    }

    #[test]
    fn an_entrance_starts_hidden_eases_out_and_stops_drawing() {
        let (mut view, deltas) = open_card();
        assert_eq!(
            deltas.borrow().first().copied(),
            Some(0.0),
            "starts at rest"
        );
        assert!(next_frame(&mut view) > 0, "an entrance asks for frames");

        // A third of the way through, an ease-out is well past a third.
        view.app().advance_clock(Duration::from_millis(50));
        next_frame(&mut view);
        let mid = *deltas.borrow().last().unwrap();
        assert!(mid > 0.5 && mid < 1.0, "mid-flight value {mid}");

        view.app()
            .advance_clock(MotionDuration::Standard.duration() + Duration::from_millis(20));
        next_frame(&mut view);
        assert_eq!(deltas.borrow().last().copied(), Some(1.0), "ends in place");

        // Settled: no element asks for another frame, so an idle window
        // stays idle.
        assert_eq!(next_frame(&mut view), 0);
        assert_eq!(next_frame(&mut view), 0);
    }

    #[test]
    fn reduce_motion_draws_the_end_state_once() {
        let deltas = Rc::new(RefCell::new(Vec::new()));
        let mut view = ViewTest::open({
            let deltas = deltas.clone();
            move |_, cx: &mut Context<EnteringCard>| {
                cx.set_reduce_motion(true);
                EnteringCard { deltas }
            }
        });
        view.app().run_until_parked();
        assert_eq!(deltas.borrow().last().copied(), Some(1.0));
        assert_eq!(next_frame(&mut view), 0, "nothing animates");
    }
}
