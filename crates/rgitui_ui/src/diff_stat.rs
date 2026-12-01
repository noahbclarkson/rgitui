use std::time::Instant;

use gpui::prelude::*;
use gpui::{div, px, App, ElementId, SharedString, Window};
use rgitui_theme::motion::COUNT_DURATION;
use rgitui_theme::{ActiveTheme, Color, MotionEasing, StyledExt};

use crate::{Label, LabelSize};

const TOTAL_BLOCKS: usize = 5;

/// A compact diff stat display showing additions/deletions with a colored bar.
///
/// Renders as: `+3 -2 [=====]` where the bar uses green for additions and red
/// for deletions, proportional to their share of total changes.
#[derive(IntoElement)]
pub struct DiffStat {
    added: usize,
    removed: usize,
    counting: Option<ElementId>,
}

impl DiffStat {
    pub fn new(added: usize, removed: usize) -> Self {
        Self {
            added,
            removed,
            counting: None,
        }
    }

    /// Counts up or down to new numbers instead of swapping them in.
    ///
    /// `id` says whose numbers these are. It must name the thing counted (a
    /// file's path, say) and not its place on screen: the count runs between
    /// the numbers last drawn under the same id, so a row index would count
    /// from one file's lines to another's whenever the list shifted. Numbers
    /// drawn under an id for the first time appear as they are.
    pub fn count_changes(mut self, id: impl Into<ElementId>) -> Self {
        self.counting = Some(id.into());
        self
    }

    /// The numbers to draw this frame.
    fn shown(&self, window: &mut Window, cx: &mut App) -> (usize, usize) {
        let target = (self.added, self.removed);
        let Some(id) = self.counting.clone() else {
            return target;
        };
        let now = cx.background_executor().now();
        let reduce_motion = cx.reduce_motion();
        window.with_global_id(id, |global_id, window| {
            window.with_element_state(global_id, |counting: Option<Counting>, window| {
                let mut counting = counting.unwrap_or_else(|| Counting::settled(target, now));
                counting.retarget(target, now);
                let shown = if reduce_motion {
                    target
                } else {
                    counting.shown(now)
                };
                if shown != target {
                    window.request_animation_frame();
                }
                (shown, counting)
            })
        })
    }
}

/// A pair of counts on its way from the numbers last shown to the current
/// ones.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Counting {
    from: (usize, usize),
    to: (usize, usize),
    started: Instant,
}

impl Counting {
    fn settled(at: (usize, usize), now: Instant) -> Self {
        Self {
            from: at,
            to: at,
            started: now,
        }
    }

    /// Heads for `target`, setting off from whatever is on screen at `now` so
    /// a change that arrives mid-count does not jump back first.
    fn retarget(&mut self, target: (usize, usize), now: Instant) {
        if self.to != target {
            self.from = self.shown(now);
            self.to = target;
            self.started = now;
        }
    }

    fn shown(&self, now: Instant) -> (usize, usize) {
        let elapsed = now.saturating_duration_since(self.started);
        let progress =
            MotionEasing::Enter.apply(elapsed.as_secs_f32() / COUNT_DURATION.as_secs_f32());
        (
            count_between(self.from.0, self.to.0, progress),
            count_between(self.from.1, self.to.1, progress),
        )
    }
}

/// The whole number `progress` of the way from `from` to `to`.
fn count_between(from: usize, to: usize, progress: f32) -> usize {
    if progress >= 1.0 {
        return to;
    }
    let (from, to) = (from as f64, to as f64);
    (from + (to - from) * f64::from(progress)).round() as usize
}

impl RenderOnce for DiffStat {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (added, removed) = self.shown(window, cx);
        let added_color = Color::Added.color(cx);
        let deleted_color = Color::Deleted.color(cx);
        let neutral_color = cx.colors().text_disabled;

        let total = added + removed;

        let (green_blocks, red_blocks) = if total == 0 {
            (0, 0)
        } else {
            let green = (added * TOTAL_BLOCKS).div_ceil(total);
            let green = green.min(TOTAL_BLOCKS);
            let red = TOTAL_BLOCKS - green;
            (green, red)
        };

        let additions_str: SharedString = format!("+{added}").into();
        let deletions_str: SharedString = format!("-{removed}").into();

        let mut bar = div().h_flex().gap(px(1.));

        for i in 0..TOTAL_BLOCKS {
            let color = if total == 0 {
                neutral_color
            } else if i < green_blocks {
                added_color
            } else if i < green_blocks + red_blocks {
                deleted_color
            } else {
                neutral_color
            };
            bar = bar.child(div().w(px(4.)).h(px(10.)).rounded(px(1.)).bg(color));
        }

        div()
            .h_flex()
            .gap(px(4.))
            .flex_shrink_0()
            .items_center()
            .child(
                Label::new(additions_str)
                    .size(LabelSize::XSmall)
                    .color(Color::Added),
            )
            .child(
                Label::new(deletions_str)
                    .size(LabelSize::XSmall)
                    .color(Color::Deleted),
            )
            .child(bar)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{Context, Render};
    use rgitui_test_support::ViewTest;

    use super::*;

    #[test]
    fn a_count_steps_through_whole_numbers_and_ends_on_the_new_one() {
        assert_eq!(count_between(3, 4, 0.4), 3);
        assert_eq!(count_between(3, 4, 0.6), 4);
        assert_eq!(count_between(10, 110, 0.25), 35);
        assert_eq!(count_between(9, 2, 0.5), 6, "counts down as well as up");
        assert_eq!(count_between(0, usize::MAX, 1.0), usize::MAX);
    }

    #[test]
    fn a_count_runs_from_the_numbers_shown_to_the_new_ones() {
        let start = Instant::now();
        let mut counting = Counting::settled((10, 4), start);
        assert_eq!(counting.shown(start + COUNT_DURATION), (10, 4));

        counting.retarget((110, 0), start);
        assert_eq!(
            counting.shown(start),
            (10, 4),
            "sets off from what was shown"
        );
        let (added, removed) = counting.shown(start + COUNT_DURATION / 4);
        assert!(added > 10 && added < 110, "mid-count additions {added}");
        assert!(removed < 4, "mid-count deletions {removed}");
        assert_eq!(counting.shown(start + COUNT_DURATION), (110, 0));
        assert_eq!(counting.shown(start + COUNT_DURATION * 3), (110, 0));
    }

    #[test]
    fn a_change_mid_count_carries_on_from_where_the_count_had_got_to() {
        let start = Instant::now();
        let mut counting = Counting::settled((0, 0), start);
        counting.retarget((100, 0), start);
        let partway = start + COUNT_DURATION / 8;
        let shown = counting.shown(partway);
        assert!(shown.0 > 0 && shown.0 < 100);

        counting.retarget((200, 0), partway);
        assert_eq!(counting.shown(partway), shown, "no jump back to the start");
        assert_eq!(counting.shown(partway + COUNT_DURATION), (200, 0));

        // Being drawn again with the same numbers does not start it over.
        let later = partway + COUNT_DURATION / 2;
        let before = counting;
        counting.retarget((200, 0), later);
        assert_eq!(counting, before);
    }

    struct Stat {
        added: usize,
    }

    impl Render for Stat {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(DiffStat::new(self.added, 2).count_changes("stat"))
        }
    }

    /// Delivers the next frame and reports how many frame callbacks were
    /// waiting for it: zero means nothing asked to be drawn again.
    fn next_frame(view: &mut ViewTest<Stat>) -> usize {
        let callbacks = view.update(|_, window, cx| window.simulate_next_frame(cx));
        view.app().run_until_parked();
        view.draw();
        callbacks
    }

    fn set_added(view: &mut ViewTest<Stat>, added: usize) {
        view.update(|stat, _, cx| {
            stat.added = added;
            cx.notify();
        });
        view.draw();
    }

    #[test]
    fn numbers_drawn_for_the_first_time_do_not_count() {
        let mut view = ViewTest::open(|_, _| Stat { added: 40 });
        view.draw();
        assert_eq!(next_frame(&mut view), 0);
    }

    #[test]
    fn changed_numbers_count_for_a_moment_and_then_stop_drawing() {
        let mut view = ViewTest::open(|_, _| Stat { added: 40 });
        view.draw();

        set_added(&mut view, 400);
        assert!(next_frame(&mut view) > 0, "a count asks for frames");
        view.app().advance_clock(COUNT_DURATION / 8);
        assert!(next_frame(&mut view) > 0, "and keeps asking while it runs");

        view.app()
            .advance_clock(COUNT_DURATION + Duration::from_millis(20));
        next_frame(&mut view);
        assert_eq!(
            next_frame(&mut view),
            0,
            "settled: an idle window stays idle"
        );
        assert_eq!(next_frame(&mut view), 0);
    }

    #[test]
    fn reduce_motion_swaps_the_numbers_in() {
        let mut view = ViewTest::open(|_, cx: &mut Context<Stat>| {
            cx.set_reduce_motion(true);
            Stat { added: 40 }
        });
        view.draw();
        set_added(&mut view, 400);
        assert_eq!(next_frame(&mut view), 0, "nothing animates");
    }
}
