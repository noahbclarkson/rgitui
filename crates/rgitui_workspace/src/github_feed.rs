//! What the Issues and Pull Requests panels share about keeping a GitHub list
//! current: when to ask again, which details to fetch ahead, where the
//! selection goes when the rows change, and the notices that say why rows
//! may be out of date.

use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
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

/// A list held a page at a time: what the list request returned, then one
/// entry for each page fetched with Load more.
#[derive(Debug)]
pub(crate) struct PagedRows<T> {
    first: Arc<[T]>,
    /// How many of GitHub's pages `first` holds: one, or every page of a list
    /// that is fetched whole.
    first_page_count: usize,
    /// The pages after those, in order.
    more: Vec<Arc<[T]>>,
    /// GitHub has another page after the last one held.
    has_more: bool,
}

impl<T: Clone> PagedRows<T> {
    pub fn new() -> Self {
        Self {
            first: Vec::new().into(),
            first_page_count: 1,
            more: Vec::new(),
            has_more: false,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn has_more(&self) -> bool {
        self.has_more
    }

    /// The number of the page after the last one held.
    pub fn next_page(&self) -> usize {
        self.first_page_count + self.more.len() + 1
    }

    /// Whether `page` is one of the pages fetched with Load more.
    pub fn holds_later_page(&self, page: usize) -> bool {
        self.later_pages().contains(&page)
    }

    fn later_pages(&self) -> Range<usize> {
        self.first_page_count + 1..self.next_page()
    }

    fn later_index(&self, page: usize) -> Option<usize> {
        page.checked_sub(self.first_page_count + 1)
    }

    /// Replace what the list request returned: `items`, spanning `page_count`
    /// of GitHub's pages, with `has_more` saying whether a page follows them.
    ///
    /// Returns the later pages this puts in doubt. Every list is sorted by
    /// most recent update, so a row added, removed or updated anywhere shows
    /// as a change in the order of the first rows, and moves the boundary
    /// every later page was cut at: a page fetched before the change can
    /// repeat a row or miss one. Those pages are kept, so the list does not
    /// collapse under the reader, and are to be asked for again.
    pub fn set_first(
        &mut self,
        items: Arc<[T]>,
        page_count: usize,
        has_more: bool,
        number: impl Fn(&T) -> u64,
    ) -> Range<usize> {
        let page_count = page_count.max(1);
        let reordered = !self.first.iter().map(&number).eq(items.iter().map(&number));
        self.first = items;
        // Later pages are numbered from the first ones; a different count, or
        // nothing after the first ones at all, leaves them naming nothing.
        if page_count != self.first_page_count || !has_more {
            self.more.clear();
        }
        self.first_page_count = page_count;
        if self.more.is_empty() {
            self.has_more = has_more;
            return 0..0;
        }
        if reordered {
            self.later_pages()
        } else {
            0..0
        }
    }

    /// Store later page `page`: the next one, or a newer copy of one held.
    /// A held page that turns out to be the last ends the list there.
    pub fn set_page(&mut self, page: usize, items: Arc<[T]>, has_more: bool) {
        let Some(index) = self.later_index(page) else {
            return;
        };
        if index < self.more.len() {
            self.more[index] = items;
            if !has_more {
                self.more.truncate(index + 1);
            }
        } else if index == self.more.len() {
            self.more.push(items);
        } else {
            return;
        }
        if index + 1 == self.more.len() {
            self.has_more = has_more;
        }
    }

    /// Forget later page `page` and every page after it, leaving Load more to
    /// fetch them again.
    pub fn drop_from(&mut self, page: usize) {
        let Some(index) = self.later_index(page) else {
            return;
        };
        if index < self.more.len() {
            self.more.truncate(index);
            self.has_more = true;
        }
    }

    /// Every row held, in order, each listed once.
    pub fn rows(&self, number: impl Fn(&T) -> u64) -> Vec<T> {
        let mut rows = self.first.to_vec();
        for page in &self.more {
            rows = merge_pages(&rows, page, &number);
        }
        rows
    }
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

    fn page(rows: &[u64]) -> Arc<[u64]> {
        rows.to_vec().into()
    }

    #[test]
    fn load_more_continues_after_every_page_the_list_request_fetched() {
        let mut rows = PagedRows::new();
        assert!(rows.set_first(page(&[1, 2, 3]), 1, true, |n| *n).is_empty());
        assert_eq!(rows.next_page(), 2);

        // An open list fetched whole holds ten pages already, so the page
        // after them is the eleventh, not the second.
        let mut whole = PagedRows::new();
        assert!(whole
            .set_first(page(&[1, 2, 3]), 10, true, |n| *n)
            .is_empty());
        assert_eq!(whole.next_page(), 11);
        whole.set_page(11, page(&[4, 5]), true);
        assert_eq!(whole.next_page(), 12);
        assert_eq!(whole.rows(|n| *n), vec![1, 2, 3, 4, 5]);

        // A page from before the count was known names nothing now.
        whole.set_page(2, page(&[9]), false);
        assert_eq!(whole.rows(|n| *n), vec![1, 2, 3, 4, 5]);
        assert!(whole.has_more());
    }

    #[test]
    fn a_changed_first_page_puts_every_later_page_in_doubt() {
        let mut rows = PagedRows::new();
        rows.set_first(page(&[1, 2, 3]), 1, true, |n| *n);
        rows.set_page(2, page(&[4, 5, 6]), true);
        rows.set_page(3, page(&[7, 8]), false);
        assert!(!rows.has_more());

        // The same rows in the same order moved no boundary.
        assert!(rows.set_first(page(&[1, 2, 3]), 1, true, |n| *n).is_empty());

        // A new row pushed 3 onto page two, which the copy held does not
        // list: both later pages are asked for again, and until they answer
        // the rows still held stay on screen.
        assert_eq!(rows.set_first(page(&[0, 1, 2]), 1, true, |n| *n), 2..4);
        assert_eq!(rows.rows(|n| *n), vec![0, 1, 2, 4, 5, 6, 7, 8]);

        rows.set_page(2, page(&[3, 4, 5]), true);
        rows.set_page(3, page(&[6, 7, 8]), false);
        assert_eq!(rows.rows(|n| *n), vec![0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(!rows.has_more());
    }

    #[test]
    fn a_later_page_that_cannot_be_confirmed_goes_back_to_load_more() {
        let mut rows = PagedRows::new();
        rows.set_first(page(&[1, 2]), 1, true, |n| *n);
        rows.set_page(2, page(&[3, 4]), true);
        rows.set_page(3, page(&[5, 6]), false);

        rows.drop_from(3);
        assert_eq!(rows.rows(|n| *n), vec![1, 2, 3, 4]);
        assert!(rows.has_more(), "the dropped page can be loaded again");
        assert_eq!(rows.next_page(), 3);

        rows.drop_from(7);
        assert_eq!(rows.next_page(), 3, "a page not held drops nothing");
    }

    #[test]
    fn a_list_that_shrank_drops_the_pages_past_its_end() {
        let mut rows = PagedRows::new();
        rows.set_first(page(&[1, 2]), 1, true, |n| *n);
        rows.set_page(2, page(&[3, 4]), true);
        rows.set_page(3, page(&[5, 6]), true);

        // Page two is confirmed as the last: page three no longer exists.
        rows.set_page(2, page(&[3]), false);
        assert_eq!(rows.rows(|n| *n), vec![1, 2, 3]);
        assert!(!rows.has_more());
        assert!(!rows.holds_later_page(3));

        // And a first page with nothing after it leaves no later pages.
        rows.set_first(page(&[1, 2]), 1, true, |n| *n);
        rows.set_page(2, page(&[3]), false);
        assert!(rows.set_first(page(&[2]), 1, false, |n| *n).is_empty());
        assert_eq!(rows.rows(|n| *n), vec![2]);
        assert!(!rows.has_more());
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
