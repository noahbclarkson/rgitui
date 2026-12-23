//! Where the sidebar's sections and rows sit, worked out from their heights so
//! the keyboard cursor can be scrolled to without waiting for a draw.

/// One section's heights, top to bottom.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct SectionShape {
    /// The header, with the filter line under it. Zero for a section that is
    /// not shown.
    pub header: f32,
    /// The visible part of the section's list.
    pub list: f32,
    /// One row of that list.
    pub row: f32,
    /// What follows the list: a placeholder, the rule below the refs.
    pub after: f32,
}

impl SectionShape {
    fn height(self) -> f32 {
        self.header + self.list + self.after
    }
}

/// The scroll position closest to `scroll` that shows `height` at `top` whole
/// in a view `viewport` tall. Something taller than the view shows its top.
pub(super) fn nearest_scroll(scroll: f32, viewport: f32, top: f32, height: f32) -> f32 {
    if top < scroll || height >= viewport {
        top
    } else if top + height > scroll + viewport {
        top + height - viewport
    } else {
        scroll
    }
}

/// How far down the panel's content `row` of `sections[section]` will be once
/// its own list, now at `list_scroll`, has scrolled it into view, and how tall
/// it is. `None` for the row is the section's header.
pub(super) fn row_span(
    sections: &[SectionShape],
    section: usize,
    row: Option<usize>,
    list_scroll: f32,
) -> (f32, f32) {
    let top: f32 = sections[..section].iter().map(|shape| shape.height()).sum();
    let shape = sections[section];
    let Some(row) = row else {
        return (top, shape.header);
    };
    let in_list = row as f32 * shape.row;
    let list_scroll = nearest_scroll(list_scroll, shape.list, in_list, shape.row);
    (top + shape.header + in_list - list_scroll, shape.row)
}

/// Cuts the lists that scroll to whole rows: half a row at the end of one reads
/// as a broken line above the next header. Rows' worth of space this frees goes
/// back to the first lists that can use it.
pub(super) fn snap_to_rows(heights: &mut [f32], desired: &[f32], rows: &[f32]) {
    let mut freed = 0.0;
    for ((height, desired), row) in heights.iter_mut().zip(desired).zip(rows) {
        if *height < *desired && *row > 0.0 {
            let whole = ((*height / row + 0.01).floor() * row).max(*row);
            freed += *height - whole;
            *height = whole;
        }
    }
    for ((height, desired), row) in heights.iter_mut().zip(desired).zip(rows) {
        while *row > 0.0 && *height + 0.5 < *desired && freed + 0.01 >= *row {
            *height += row;
            freed -= row;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTIONS: [SectionShape; 3] = [
        SectionShape {
            header: 24.0,
            list: 72.0,
            row: 24.0,
            after: 0.0,
        },
        SectionShape {
            header: 24.0,
            list: 0.0,
            row: 24.0,
            after: 28.0,
        },
        SectionShape {
            header: 24.0,
            list: 80.0,
            row: 40.0,
            after: 9.0,
        },
    ];

    #[test]
    fn what_is_in_view_does_not_move() {
        assert_eq!(nearest_scroll(50.0, 200.0, 60.0, 24.0), 50.0);
        assert_eq!(nearest_scroll(50.0, 200.0, 226.0, 24.0), 50.0);
    }

    #[test]
    fn what_is_out_of_view_moves_to_the_nearer_edge() {
        assert_eq!(nearest_scroll(50.0, 200.0, 26.0, 24.0), 26.0);
        assert_eq!(nearest_scroll(50.0, 200.0, 250.0, 24.0), 74.0);
        assert_eq!(nearest_scroll(0.0, 20.0, 48.0, 24.0), 48.0);
    }

    #[test]
    fn a_row_is_found_past_the_sections_above_it() {
        assert_eq!(row_span(&SECTIONS, 0, None, 0.0), (0.0, 24.0));
        assert_eq!(row_span(&SECTIONS, 0, Some(1), 0.0), (48.0, 24.0));
        assert_eq!(row_span(&SECTIONS, 1, None, 0.0), (96.0, 24.0));
        assert_eq!(row_span(&SECTIONS, 2, Some(1), 0.0), (212.0, 40.0));
    }

    #[test]
    fn a_row_its_own_list_has_to_scroll_to_ends_up_at_the_lists_edge() {
        // Row 9 of a three-row list becomes the last one showing.
        assert_eq!(row_span(&SECTIONS, 0, Some(9), 0.0), (72.0, 24.0));
        // Going back up from there, row 2 becomes the first.
        assert_eq!(row_span(&SECTIONS, 0, Some(2), 168.0), (24.0, 24.0));
    }

    #[test]
    fn a_scrolling_list_shows_whole_rows() {
        let snapped = |heights: [f32; 3], desired: [f32; 3]| {
            let mut heights = heights;
            snap_to_rows(&mut heights, &desired, &[24.0, 24.0, 40.0]);
            heights
        };
        // A list that fits is left as it is.
        assert_eq!(
            snapped([100.0, 72.0, 0.0], [240.0, 72.0, 0.0]),
            [96.0, 72.0, 0.0]
        );
        // The two part rows make a whole one, for the first list.
        assert_eq!(
            snapped([110.0, 110.0, 0.0], [240.0, 240.0, 0.0]),
            [120.0, 96.0, 0.0]
        );
        // A list never shrinks to nothing.
        assert_eq!(snapped([10.0, 0.0, 0.0], [48.0, 0.0, 0.0])[0], 24.0);
    }
}
