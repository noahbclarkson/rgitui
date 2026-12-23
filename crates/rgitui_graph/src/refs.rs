//! Which refs a commit row shows, and how they look.
//!
//! A row shows one ref chip and folds the rest into a `+N` chip whose tooltip
//! names them, as Zed's git graph does (`git_ui/src/git_graph.rs`), so a commit
//! carrying a branch, its remote and a tag still has room for its subject.
//! Every chip follows one rule: its icon says what kind of ref it is
//! (branch or tag), a filled chip is local and an outlined one exists only on a
//! remote, and the checked-out branch carries a check mark and a stronger tint.
//! The chip borrows its lane's colour, which ties it to the line it labels.

use gpui::prelude::*;
use gpui::{div, rems, AnyElement, ElementId, Hsla, SharedString};
use rgitui_git::{compact_ref_labels, CompactRefLabel, RefLabel};
use rgitui_i18n::t;
use rgitui_theme::{Color, StyledExt};
use rgitui_ui::{Icon, IconName, IconSize, Label, LabelSize, Tooltip};

/// One ref as a commit row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowRef {
    pub(crate) label: CompactRefLabel,
    /// Whether this is the branch HEAD is on.
    pub(crate) checked_out: bool,
}

/// Display priority: what a row with room for one chip should show.
fn priority(row_ref: &RowRef) -> u8 {
    match row_ref.label.label {
        RefLabel::Head => 0,
        RefLabel::LocalBranch(_) if row_ref.checked_out => 1,
        RefLabel::LocalBranch(_) => 2,
        RefLabel::Tag(_) => 3,
        RefLabel::RemoteBranch(_) => 4,
    }
}

/// A commit's refs in the order its row shows them: a detached HEAD, the
/// checked-out branch, other local branches, tags, then remote-only branches.
///
/// An attached HEAD is not a chip of its own. The branch it is on carries the
/// HEAD marker instead, so `HEAD` and `main` never spend two chips on one fact.
/// `head_branch` names that branch when it is known; otherwise the first local
/// branch on HEAD's commit is taken to be it. A detached HEAD keeps its chip,
/// first, because it is the state the user most needs to notice.
pub(crate) fn ordered_row_refs(
    refs: &[RefLabel],
    head_branch: Option<&str>,
    head_detached: bool,
) -> Vec<RowRef> {
    let compact = compact_ref_labels(refs);
    let attached_head_here = !head_detached
        && compact
            .iter()
            .any(|row_ref| row_ref.label == RefLabel::Head);
    let checked_out: Option<String> = attached_head_here
        .then(|| {
            let mut locals = compact.iter().filter_map(|row_ref| match &row_ref.label {
                RefLabel::LocalBranch(name) => Some(name.as_str()),
                _ => None,
            });
            let first = locals.clone().next();
            head_branch
                .and_then(|branch| locals.find(|name| *name == branch))
                .or(first)
                .map(str::to_string)
        })
        .flatten();

    let mut row_refs: Vec<RowRef> = compact
        .into_iter()
        .filter(|row_ref| !(attached_head_here && row_ref.label == RefLabel::Head))
        .map(|label| {
            let checked_out = matches!(
                &label.label,
                RefLabel::LocalBranch(name) if checked_out.as_deref() == Some(name.as_str())
            );
            RowRef { label, checked_out }
        })
        .collect();
    row_refs.sort_by_key(priority);
    row_refs
}

/// The tooltip text for a chip: the full ref name, plus the remotes a local
/// branch is in step with.
fn chip_tooltip(row_ref: &RowRef, detached_text: &SharedString) -> SharedString {
    let name: SharedString = match &row_ref.label.label {
        RefLabel::Head => detached_text.clone(),
        other => other.display_name().to_string().into(),
    };
    if row_ref.label.remotes.is_empty() {
        name
    } else {
        t!(
            "graph.ref.also_on",
            name = name,
            remotes = row_ref.label.remotes.join(", ")
        )
    }
}

/// Colours a row's chips are drawn with.
#[derive(Clone, Copy)]
pub(crate) struct ChipColors {
    /// The colour of the lane the commit sits on.
    pub(crate) lane: Hsla,
    /// The status colour a detached HEAD is drawn in elsewhere in the app.
    pub(crate) warning: Hsla,
}

fn ref_chip(
    id: ElementId,
    row_ref: &RowRef,
    detached_text: &SharedString,
    colors: ChipColors,
) -> AnyElement {
    let (icon, icon_color, fill, border, label_color) = match &row_ref.label.label {
        RefLabel::Head => (
            IconName::AlertTriangle,
            colors.warning,
            colors.warning.opacity(0.16),
            colors.warning.opacity(0.45),
            Color::Default,
        ),
        RefLabel::LocalBranch(_) if row_ref.checked_out => (
            IconName::Check,
            colors.lane,
            colors.lane.opacity(0.2),
            colors.lane.opacity(0.5),
            Color::Default,
        ),
        RefLabel::LocalBranch(_) => (
            IconName::GitBranch,
            colors.lane,
            colors.lane.opacity(0.08),
            colors.lane.opacity(0.28),
            Color::Muted,
        ),
        RefLabel::Tag(_) => (
            IconName::Tag,
            colors.lane,
            colors.lane.opacity(0.08),
            colors.lane.opacity(0.28),
            Color::Muted,
        ),
        // Outlined, not filled: the branch exists only on a remote.
        RefLabel::RemoteBranch(_) => (
            IconName::GitBranch,
            colors.lane.opacity(0.7),
            gpui::transparent_black(),
            colors.lane.opacity(0.28),
            Color::Muted,
        ),
    };
    let text: SharedString = match &row_ref.label.label {
        RefLabel::Head => detached_text.clone(),
        other => other.display_name().to_string().into(),
    };
    let tooltip = chip_tooltip(row_ref, detached_text);
    let hover_border = Hsla {
        a: (border.a + 0.3).min(1.0),
        ..border
    };

    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .max_w(rems(14.))
        .h(rems(1.125))
        .px_1()
        .gap_1()
        .rounded_small()
        .border_1()
        .border_color(border)
        .bg(fill)
        .overflow_hidden()
        // The outline firms under the pointer: the chip has a tooltip of its
        // own, and this says which element it belongs to.
        .hover(move |s| s.border_color(hover_border))
        .tooltip(Tooltip::text(tooltip))
        .child(
            Icon::new(icon)
                .size(IconSize::XSmall)
                .color(Color::Custom(icon_color)),
        )
        .child(
            div().min_w_0().child(
                Label::new(text)
                    .size(LabelSize::XSmall)
                    .color(label_color)
                    .truncate(),
            ),
        )
        .into_any_element()
}

fn count_chip(
    id: ElementId,
    hidden: &[RowRef],
    detached_text: &SharedString,
    colors: ChipColors,
) -> AnyElement {
    let names: SharedString = hidden
        .iter()
        .map(|row_ref| chip_tooltip(row_ref, detached_text).to_string())
        .collect::<Vec<_>>()
        .join("\n")
        .into();
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .h(rems(1.125))
        .px_1()
        .rounded_small()
        .border_1()
        .border_color(colors.lane.opacity(0.28))
        .hover(move |s| s.border_color(colors.lane.opacity(0.6)))
        .tooltip(Tooltip::text(names))
        .child(
            Label::new(SharedString::from(format!("+{}", hidden.len())))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .into_any_element()
}

/// About how wide [`render_row_refs`] draws `refs`, at the default UI font
/// size and with the space after them. Used to guess whether a subject is cut.
pub(crate) fn row_refs_width(refs: &[RowRef], detached_text: &SharedString) -> f32 {
    /// A chip's padding, outline, icon and gaps.
    const CHIP_FRAME: f32 = 32.0;
    const CHAR: f32 = 6.0;
    const WIDEST_CHIP: f32 = 14.0 * 16.0;
    const COUNT_CHIP: f32 = 30.0;
    let Some((primary, hidden)) = refs.split_first() else {
        return 0.0;
    };
    let name = match &primary.label.label {
        RefLabel::Head => detached_text.as_ref(),
        other => other.display_name(),
    };
    let chip = (CHIP_FRAME + CHAR * name.chars().count() as f32).min(WIDEST_CHIP);
    chip + if hidden.is_empty() { 0.0 } else { COUNT_CHIP }
}

/// The chip naming the worktree a pending-changes row belongs to, in the colour
/// of the lane its commit is on.
pub(crate) fn worktree_chip(
    id: ElementId,
    name: String,
    tooltip: SharedString,
    lane: Hsla,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        // The row's other text gives way first: the name says whose changes.
        .flex_none()
        .max_w(rems(14.))
        .h(rems(1.125))
        .px_1()
        .gap_1()
        .rounded_small()
        .border_1()
        .border_color(lane.opacity(0.28))
        .bg(lane.opacity(0.08))
        .overflow_hidden()
        .tooltip(Tooltip::text(tooltip))
        .child(
            Icon::new(IconName::Folder)
                .size(IconSize::XSmall)
                .color(Color::Custom(lane)),
        )
        .child(
            div().min_w_0().child(
                Label::new(name)
                    .size(LabelSize::XSmall)
                    .color(Color::Default)
                    .truncate(),
            ),
        )
        .into_any_element()
}

/// The chips for one row: the highest-priority ref, then a `+N` chip for the
/// rest. Empty when the commit has no refs.
pub(crate) fn render_row_refs(
    row_index: usize,
    refs: &[RowRef],
    detached_text: &SharedString,
    colors: ChipColors,
) -> Vec<AnyElement> {
    let Some((primary, hidden)) = refs.split_first() else {
        return Vec::new();
    };
    let mut chips = vec![ref_chip(
        ElementId::NamedInteger("graph-ref-chip".into(), row_index as u64),
        primary,
        detached_text,
        colors,
    )];
    if !hidden.is_empty() {
        chips.push(count_chip(
            ElementId::NamedInteger("graph-ref-count".into(), row_index as u64),
            hidden,
            detached_text,
            colors,
        ));
    }
    chips
}

/// Every ref of a commit as a chip, in display order, for a surface with room
/// to show them all — the commit details beside the graph. Drawn by the same
/// rule as the graph's rows so a ref looks the same in both places.
///
/// `id` names the chips' element ids; `detached_text` labels a detached HEAD.
pub fn ref_chips(
    id: &'static str,
    refs: &[RefLabel],
    head_branch: Option<&str>,
    head_detached: bool,
    lane: Hsla,
    warning: Hsla,
    detached_text: SharedString,
) -> Vec<AnyElement> {
    let colors = ChipColors { lane, warning };
    ordered_row_refs(refs, head_branch, head_detached)
        .iter()
        .enumerate()
        .map(|(index, row_ref)| {
            ref_chip(
                ElementId::NamedInteger(id.into(), index as u64),
                row_ref,
                &detached_text,
                colors,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(refs: &[RowRef]) -> Vec<(String, bool)> {
        refs.iter()
            .map(|row_ref| {
                (
                    row_ref.label.label.display_name().to_string(),
                    row_ref.checked_out,
                )
            })
            .collect()
    }

    #[test]
    fn an_attached_head_marks_its_branch_instead_of_taking_a_chip() {
        let refs = [
            RefLabel::Head,
            RefLabel::LocalBranch("feature".into()),
            RefLabel::RemoteBranch("origin/feature".into()),
        ];
        let ordered = ordered_row_refs(&refs, Some("feature"), false);
        assert_eq!(names(&ordered), vec![("feature".to_string(), true)]);
        assert_eq!(ordered[0].label.remotes, vec!["origin".to_string()]);
    }

    #[test]
    fn the_checked_out_branch_leads_even_when_listed_later() {
        let refs = [
            RefLabel::Tag("v1.0".into()),
            RefLabel::LocalBranch("main".into()),
            RefLabel::Head,
            RefLabel::LocalBranch("release".into()),
        ];
        let ordered = ordered_row_refs(&refs, Some("release"), false);
        assert_eq!(
            names(&ordered),
            vec![
                ("release".to_string(), true),
                ("main".to_string(), false),
                ("v1.0".to_string(), false),
            ]
        );
    }

    #[test]
    fn without_a_known_head_branch_the_first_local_branch_is_checked_out() {
        let refs = [
            RefLabel::Head,
            RefLabel::LocalBranch("a".into()),
            RefLabel::LocalBranch("b".into()),
        ];
        let ordered = ordered_row_refs(&refs, None, false);
        assert_eq!(
            names(&ordered),
            vec![("a".to_string(), true), ("b".to_string(), false)]
        );
    }

    #[test]
    fn a_detached_head_keeps_its_chip_and_comes_first() {
        let refs = [RefLabel::Tag("v2".into()), RefLabel::Head];
        let ordered = ordered_row_refs(&refs, None, true);
        assert_eq!(
            names(&ordered),
            vec![("HEAD".to_string(), false), ("v2".to_string(), false)]
        );
    }

    #[test]
    fn rows_without_head_order_local_then_tags_then_remote_only() {
        let refs = [
            RefLabel::RemoteBranch("origin/topic".into()),
            RefLabel::Tag("v0.5".into()),
            RefLabel::LocalBranch("main".into()),
        ];
        let ordered = ordered_row_refs(&refs, Some("feature"), false);
        assert_eq!(
            names(&ordered),
            vec![
                ("main".to_string(), false),
                ("v0.5".to_string(), false),
                ("origin/topic".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_branch_named_like_head_elsewhere_is_not_checked_out_on_another_commit() {
        let refs = [RefLabel::LocalBranch("feature".into())];
        let ordered = ordered_row_refs(&refs, Some("feature"), false);
        assert_eq!(names(&ordered), vec![("feature".to_string(), false)]);
    }
}
