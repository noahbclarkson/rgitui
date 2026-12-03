//! What the Issues and Pull Requests panels share about keeping a GitHub list
//! current: when to ask again, which details to fetch ahead, where the
//! selection goes when the rows change, and the notices that say why rows
//! may be out of date.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{div, AnyElement, App, ClickEvent, Window};
use rgitui_i18n::t;
use rgitui_theme::{ActiveTheme, Color};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, Icon, IconButton, IconName, IconSize, Label, LabelSize,
};

use crate::github_view::{format_clock_time, LoadError};

/// How often a visible panel asks GitHub whether its list changed while the
/// window is in front.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How many rows from the top of a list get their details fetched ahead.
const PREFETCH_ROWS: usize = 5;

/// How many detail requests run at once.
const PREFETCH_CONCURRENCY: usize = 4;

/// Where the selection belongs after the rows are replaced: on the same item
/// if it is still listed, and nowhere otherwise.
pub(crate) fn retained_selection<T>(
    selected: Option<u64>,
    items: &[T],
    number: impl Fn(&T) -> u64,
) -> Option<usize> {
    let selected = selected?;
    items.iter().position(|item| number(item) == selected)
}

/// `base` followed by every row of `more` it does not already list. Rows move
/// between pages as they are updated, so a later page can repeat one.
pub(crate) fn merge_pages<T: Clone>(base: &[T], more: &[T], number: impl Fn(&T) -> u64) -> Vec<T> {
    let mut seen: HashSet<u64> = base.iter().map(&number).collect();
    base.iter()
        .cloned()
        .chain(
            more.iter()
                .filter(|item| seen.insert(number(item)))
                .cloned(),
        )
        .collect()
}

/// The details worth fetching before they are asked for: the first rows of
/// the list, plus the row under the keyboard.
pub(crate) fn prefetch_candidates(
    rows: impl IntoIterator<Item = u64>,
    focused: Option<u64>,
) -> Vec<u64> {
    let mut seen = HashSet::new();
    focused
        .into_iter()
        .chain(rows.into_iter().take(PREFETCH_ROWS))
        .filter(|number| seen.insert(*number))
        .collect()
}

/// Detail requests waiting to run ahead of being asked for, at most
/// [`PREFETCH_CONCURRENCY`] at a time and each item once per list refresh.
#[derive(Debug, Default)]
pub(crate) struct DetailPrefetcher {
    queue: VecDeque<u64>,
    seen: HashSet<u64>,
    in_flight: usize,
    generation: u64,
}

impl DetailPrefetcher {
    /// Forget what was fetched: the list was refreshed, or it is a different
    /// list. Requests still running no longer count against the limit.
    pub(crate) fn reset(&mut self) {
        self.queue.clear();
        self.seen.clear();
        self.in_flight = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn enqueue(&mut self, numbers: impl IntoIterator<Item = u64>) {
        for number in numbers {
            if self.seen.insert(number) {
                self.queue.push_back(number);
            }
        }
    }

    /// The next item to fetch and the generation to report it finished
    /// under, when a slot is free.
    pub(crate) fn start_next(&mut self) -> Option<(u64, u64)> {
        if self.in_flight >= PREFETCH_CONCURRENCY {
            return None;
        }
        let number = self.queue.pop_front()?;
        self.in_flight += 1;
        Some((number, self.generation))
    }

    pub(crate) fn finished(&mut self, generation: u64) {
        if generation == self.generation {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
    }
}

/// A line under the toolbar saying why the rows may be out of date: requests
/// are paused for the rate limit, or the last refresh failed. `None` when
/// neither is true.
pub(crate) fn feed_notice(
    paused_until: Option<u64>,
    error: Option<&LoadError>,
    signed_in: bool,
    retry_id: &'static str,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let colors = cx.colors();
    let (icon, color, text, retry) = match (paused_until, error) {
        (Some(until), _) => {
            let time = format_clock_time(until as i64)?;
            (
                IconName::Info,
                Color::Muted,
                t!("github.paused", time = time),
                false,
            )
        }
        (None, Some(error)) => (
            IconName::AlertTriangle,
            Color::Warning,
            t!(
                "github.refresh_failed",
                error = error.description(signed_in)
            ),
            true,
        ),
        (None, None) => return None,
    };
    Some(
        div()
            .flex()
            .flex_row()
            .items_start()
            .flex_none()
            .w_full()
            .gap_1p5()
            .px_3()
            .py_1()
            .bg(colors.surface_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .flex_none()
                    .pt_0p5()
                    .child(Icon::new(icon).size(IconSize::XSmall).color(color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(text).size(LabelSize::XSmall).color(color)),
            )
            .when(retry, |el| {
                el.child(
                    IconButton::new(retry_id, IconName::Refresh)
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .tooltip(t!("common.retry"))
                        .on_click(on_retry),
                )
            })
            .into_any_element(),
    )
}

/// The button under a list that shows only its first page.
pub(crate) fn load_more_footer(
    id: &'static str,
    loading: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .justify_center()
        .flex_none()
        .w_full()
        .py_1()
        .border_t_1()
        .border_color(cx.colors().border_variant)
        .child(
            Button::new(id, t!("github.load_more"))
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Subtle)
                .disabled(loading)
                .on_click(on_click),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selection_follows_its_item_to_a_new_position() {
        let items = [5u64, 9, 3];
        assert_eq!(retained_selection(Some(3), &items, |n| *n), Some(2));
        assert_eq!(retained_selection(Some(4), &items, |n| *n), None);
        assert_eq!(retained_selection(None, &items, |n| *n), None);
    }

    #[test]
    fn a_later_page_adds_only_rows_not_already_listed() {
        assert_eq!(
            merge_pages(&[1u64, 2, 3], &[3, 4, 4, 5], |n| *n),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(merge_pages::<u64>(&[], &[], |n| *n), Vec::<u64>::new());
    }

    #[test]
    fn prefetch_takes_the_focused_row_and_the_first_rows_once() {
        assert_eq!(prefetch_candidates(1..=10, None), vec![1, 2, 3, 4, 5]);
        assert_eq!(prefetch_candidates(1..=10, Some(8)), vec![8, 1, 2, 3, 4, 5]);
        assert_eq!(prefetch_candidates(1..=10, Some(2)), vec![2, 1, 3, 4, 5]);
        assert_eq!(prefetch_candidates([], Some(7)), vec![7]);
    }

    #[test]
    fn the_prefetcher_runs_at_most_four_at_once_and_each_item_once() {
        let mut prefetcher = DetailPrefetcher::default();
        prefetcher.enqueue([1, 2, 3, 4, 5, 6, 1, 2]);
        let started: Vec<_> = std::iter::from_fn(|| prefetcher.start_next()).collect();
        assert_eq!(started.len(), 4);
        assert_eq!(
            started.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );

        let (_, generation) = started[0];
        prefetcher.finished(generation);
        assert_eq!(prefetcher.start_next().map(|(n, _)| n), Some(5));
        assert_eq!(prefetcher.start_next(), None);

        prefetcher.enqueue([3]);
        prefetcher.finished(generation);
        assert_eq!(prefetcher.start_next().map(|(n, _)| n), Some(6));
    }

    #[test]
    fn a_reset_forgets_the_queue_and_ignores_late_finishes() {
        let mut prefetcher = DetailPrefetcher::default();
        prefetcher.enqueue([1, 2, 3, 4]);
        let (_, old_generation) = prefetcher.start_next().unwrap();
        while prefetcher.start_next().is_some() {}
        prefetcher.reset();

        prefetcher.enqueue([1, 2, 3, 4, 5]);
        let started: Vec<_> = std::iter::from_fn(|| prefetcher.start_next()).collect();
        assert_eq!(started.len(), 4, "the old requests no longer hold slots");
        prefetcher.finished(old_generation);
        assert_eq!(prefetcher.start_next(), None, "a late finish frees nothing");
    }
}
