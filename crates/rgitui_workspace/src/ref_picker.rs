//! The ref picker: local branches, remote branches and tags in a filterable
//! list over the window, for the commands that act on one ref — switching to
//! it, merging it into the current branch, deleting it.

use gpui::prelude::*;
use gpui::{div, px, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_git::{BranchInfo, TagInfo};
use rgitui_i18n::{key, t};
use rgitui_ui::{Picker, PickerChip, PickerEvent, PickerRow, PickerText};

use crate::keymap;
use crate::time::format_relative_time_abbreviated;
use crate::CommandId;

/// What the picked ref is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefPickerMode {
    /// Check the ref out.
    Switch,
    /// Merge the ref into the current branch.
    Merge,
    /// Delete the branch, once the user confirms.
    Delete,
}

/// Which kind of ref a row stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
}

impl RefKind {
    const ALL: [RefKind; 3] = [RefKind::Local, RefKind::Remote, RefKind::Tag];

    /// The facet a row of this kind carries, which is also its id prefix.
    fn facet(self) -> &'static str {
        match self {
            RefKind::Local => "local",
            RefKind::Remote => "remote",
            RefKind::Tag => "tag",
        }
    }
}

/// A ref the user picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedRef {
    pub kind: RefKind,
    /// The short name: `main`, `origin/main`, `v1.0`.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefPickerEvent {
    Picked {
        mode: RefPickerMode,
        picked: PickedRef,
    },
}

impl RefPickerMode {
    /// Whether rows of `kind` are offered: every ref can be checked out, a
    /// tag cannot be merged by name here, and only a local branch is deleted.
    pub(crate) fn offers(self, kind: RefKind) -> bool {
        match self {
            RefPickerMode::Switch => true,
            RefPickerMode::Merge => kind != RefKind::Tag,
            RefPickerMode::Delete => kind == RefKind::Local,
        }
    }

    /// The search placeholder, naming what the ref will be used on: `None`
    /// where the general one says enough. Pure.
    fn placeholder_for(self, source: &RefSource<'_>) -> Option<gpui::SharedString> {
        match self {
            RefPickerMode::Switch => source.worktree.map(|worktree| {
                t!(
                    "ref_picker.placeholder.switch_worktree",
                    worktree = worktree
                )
            }),
            RefPickerMode::Merge => source
                .head
                .map(|branch| t!("ref_picker.placeholder.merge_into", branch = branch)),
            RefPickerMode::Delete => None,
        }
    }

    fn text(self) -> PickerText {
        let placeholder = match self {
            RefPickerMode::Switch => key!("ref_picker.placeholder.switch"),
            RefPickerMode::Merge => key!("ref_picker.placeholder.merge"),
            RefPickerMode::Delete => key!("ref_picker.placeholder.delete"),
        };
        PickerText {
            placeholder,
            empty_none: key!("ref_picker.empty"),
            empty_filter: key!("ref_picker.empty_filter"),
            empty_query: key!("ref_picker.no_match"),
            refreshable: false,
        }
    }
}

/// The repository state the rows are built from.
pub(crate) struct RefSource<'a> {
    pub branches: &'a [BranchInfo],
    pub tags: &'a [TagInfo],
    /// The checked-out branch, which no mode offers: it is already checked
    /// out, cannot be merged into itself and cannot be deleted.
    pub head: Option<&'a str>,
    /// The inspected worktree's name, when the ref is for that rather than
    /// the repository's own checkout.
    pub worktree: Option<&'a str>,
    /// When the commit a tag points at was made, where that is known.
    pub tag_time: &'a dyn Fn(git2::Oid) -> Option<i64>,
}

/// The id of the row for `name` of `kind`.
fn row_id(kind: RefKind, name: &str) -> String {
    format!("{}:{name}", kind.facet())
}

/// What a picked row id stands for. Pure.
pub(crate) fn parse_ref_id(id: &str) -> Option<PickedRef> {
    let (facet, name) = id.split_once(':')?;
    let kind = RefKind::ALL
        .into_iter()
        .find(|kind| kind.facet() == facet)?;
    (!name.is_empty()).then(|| PickedRef {
        kind,
        name: name.to_string(),
    })
}

/// The right-hand column: how far a branch is from its upstream, when it is
/// not level, and how old its last commit is.
fn trailing(
    ahead: Option<usize>,
    behind: Option<usize>,
    time: Option<i64>,
) -> Option<gpui::SharedString> {
    let age = time.map(format_relative_time_abbreviated);
    let sync = match (ahead, behind) {
        (Some(ahead), Some(behind)) if ahead > 0 || behind > 0 => Some((ahead, behind)),
        _ => None,
    };
    match (sync, age) {
        (Some((ahead, behind)), Some(age)) => Some(t!(
            "ref_picker.sync_and_age",
            ahead = ahead,
            behind = behind,
            age = age
        )),
        (Some((ahead, behind)), None) => {
            Some(t!("ref_picker.sync", ahead = ahead, behind = behind))
        }
        (None, age) => age,
    }
}

/// Newest first, with the refs whose age is unknown after the rest in the
/// order they came. Stable.
fn by_recency<T>(items: &mut [T], time: impl Fn(&T) -> Option<i64>) {
    items.sort_by_key(|item| std::cmp::Reverse(time(item).unwrap_or(i64::MIN)));
}

/// The picker's rows for `mode`: local branches, then remote branches, then
/// tags, each newest first. Pure apart from the age text, which is relative
/// to now.
pub(crate) fn ref_rows(source: &RefSource<'_>, mode: RefPickerMode) -> Vec<PickerRow> {
    let mut locals: Vec<&BranchInfo> = source
        .branches
        .iter()
        .filter(|branch| !branch.is_remote && source.head != Some(branch.name.as_str()))
        .collect();
    let mut remotes: Vec<&BranchInfo> = source
        .branches
        .iter()
        // `origin/HEAD` names the remote's default branch, which is listed
        // under its own name.
        .filter(|branch| branch.is_remote && !branch.name.ends_with("/HEAD"))
        .collect();
    let mut tags: Vec<&TagInfo> = source.tags.iter().collect();
    by_recency(&mut locals, |branch| branch.last_commit_time);
    by_recency(&mut remotes, |branch| branch.last_commit_time);
    by_recency(&mut tags, |tag| (source.tag_time)(tag.oid));

    let mut rows = Vec::new();
    if mode.offers(RefKind::Local) {
        rows.extend(locals.into_iter().map(|branch| {
            let mut row = PickerRow::new(row_id(RefKind::Local, &branch.name), branch.name.clone())
                .secondary(match &branch.upstream {
                    Some(upstream) => t!("ref_picker.tracks", upstream = upstream),
                    None => t!("ref_picker.kind.local"),
                })
                .facet(RefKind::Local.facet());
            if let Some(trailing) = trailing(branch.ahead, branch.behind, branch.last_commit_time) {
                row = row.trailing(trailing);
            }
            if mode == RefPickerMode::Delete && branch.is_merged_into_head == Some(false) {
                row = row.badge(t!("ref_picker.unmerged"));
            }
            row
        }));
    }
    if mode.offers(RefKind::Remote) {
        rows.extend(remotes.into_iter().map(|branch| {
            let row = PickerRow::new(row_id(RefKind::Remote, &branch.name), branch.name.clone())
                .secondary(t!("ref_picker.kind.remote"))
                .facet(RefKind::Remote.facet());
            match trailing(None, None, branch.last_commit_time) {
                Some(trailing) => row.trailing(trailing),
                None => row,
            }
        }));
    }
    if mode.offers(RefKind::Tag) {
        rows.extend(tags.into_iter().map(|tag| {
            let summary = tag
                .message
                .as_deref()
                .and_then(|message| message.lines().next())
                .map(str::trim)
                .filter(|line| !line.is_empty());
            let row = PickerRow::new(row_id(RefKind::Tag, &tag.name), tag.name.clone())
                .secondary(match summary {
                    Some(summary) => summary.to_string().into(),
                    None => t!("ref_picker.kind.tag"),
                })
                .facet(RefKind::Tag.facet());
            match trailing(None, None, (source.tag_time)(tag.oid)) {
                Some(trailing) => row.trailing(trailing),
                None => row,
            }
        }));
    }
    rows
}

/// The local branch a switch to `picked` should check out, when one exists:
/// the branch itself, or for a remote branch, the local branch already
/// tracking it. `None` means a remote branch with no local counterpart yet,
/// for which checking out creates one. Pure.
pub(crate) fn local_branch_for<'a>(
    picked: &PickedRef,
    branches: &'a [BranchInfo],
) -> Option<&'a str> {
    match picked.kind {
        RefKind::Local => branches
            .iter()
            .find(|branch| !branch.is_remote && branch.name == picked.name)
            .map(|branch| branch.name.as_str()),
        RefKind::Remote => branches
            .iter()
            .find(|branch| {
                !branch.is_remote && branch.upstream.as_deref() == Some(picked.name.as_str())
            })
            .map(|branch| branch.name.as_str()),
        RefKind::Tag => None,
    }
}

/// The filters over what `mode` lists. None when it lists one kind of ref.
fn chips(mode: RefPickerMode) -> Vec<PickerChip> {
    let kinds: Vec<_> = [
        (RefKind::Local, t!("ref_picker.chip.local")),
        (RefKind::Remote, t!("ref_picker.chip.remote")),
        (RefKind::Tag, t!("ref_picker.chip.tags")),
    ]
    .into_iter()
    .filter(|(kind, _)| mode.offers(*kind))
    .collect();
    if kinds.len() < 2 {
        return Vec::new();
    }
    std::iter::once(PickerChip::new("", t!("ref_picker.chip.all")))
        .chain(
            kinds
                .into_iter()
                .map(|(kind, label)| PickerChip::new(kind.facet(), label)),
        )
        .collect()
}

pub struct RefPicker {
    picker: Entity<Picker>,
    mode: RefPickerMode,
    visible: bool,
    /// Set when opened without a window; the next render resets and focuses
    /// the picker.
    reset_requested: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<RefPickerEvent> for RefPicker {}

impl RefPicker {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let picker = cx.new(Picker::new);
        cx.subscribe(
            &picker,
            |this: &mut Self, _, event: &PickerEvent, cx| match event {
                PickerEvent::Selected(id) => {
                    if let Some(picked) = parse_ref_id(id) {
                        let mode = this.mode;
                        this.dismiss(cx);
                        cx.emit(RefPickerEvent::Picked { mode, picked });
                    }
                }
                PickerEvent::Dismissed => this.dismiss(cx),
                PickerEvent::RefreshRequested => {}
            },
        )
        .detach();
        Self {
            picker,
            mode: RefPickerMode::Switch,
            visible: false,
            reset_requested: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Opens the picker on `source`'s refs for `mode`.
    pub(crate) fn show(
        &mut self,
        mode: RefPickerMode,
        source: &RefSource<'_>,
        cx: &mut Context<Self>,
    ) {
        let rows = ref_rows(source, mode);
        self.mode = mode;
        self.picker.update(cx, |picker, cx| {
            picker.set_text(mode.text(), cx);
            if let Some(placeholder) = mode.placeholder_for(source) {
                picker.set_placeholder(placeholder, cx);
            }
            picker.set_chips(chips(mode), cx);
            picker.set_rows(rows, cx);
            picker.set_selected(None, cx);
        });
        self.visible = true;
        self.reset_requested = true;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.visible = false;
            cx.notify();
        }
    }

    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }
}

impl Render for RefPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("ref-picker").into_any_element();
        }
        if std::mem::take(&mut self.reset_requested) {
            self.picker
                .update(cx, |picker, cx| picker.reset(window, cx));
        }
        // The picker draws its own card; the overlay adds the backdrop and
        // the entrance every other overlay has.
        let card = div()
            .id("ref-picker-card")
            .occlude()
            .w(px(560.))
            .max_w(gpui::relative(0.9))
            .child(self.picker.clone());
        rgitui_ui::overlay("ref-picker", rgitui_ui::OverlayPlacement::Top, card)
            .track_focus(&self.focus_handle)
            .map(|el| keymap::bind_actions(el, "RefPicker", &["Menu"], cx, Self::dispatch_command))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.dismiss(cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_ui::filter_rows;

    fn branch(name: &str, remote: bool, time: Option<i64>) -> BranchInfo {
        BranchInfo {
            name: name.into(),
            is_head: false,
            is_remote: remote,
            upstream: None,
            ahead: None,
            behind: None,
            tip_oid: None,
            author_email: None,
            last_commit_time: time,
            is_merged_into_main: None,
            is_merged_into_head: None,
        }
    }

    fn tag(name: &str, byte: u8) -> TagInfo {
        TagInfo {
            name: name.into(),
            oid: git2::Oid::from_bytes(&[byte; 20]).expect("a valid oid"),
            message: None,
        }
    }

    fn rows_for(
        branches: &[BranchInfo],
        tags: &[TagInfo],
        head: Option<&str>,
        mode: RefPickerMode,
    ) -> Vec<PickerRow> {
        let no_time = |_: git2::Oid| None;
        ref_rows(
            &RefSource {
                branches,
                tags,
                head,
                worktree: None,
                tag_time: &no_time,
            },
            mode,
        )
    }

    #[test]
    fn the_placeholder_names_what_the_ref_is_used_on() {
        let no_time = |_: git2::Oid| None;
        let source = |head, worktree| RefSource {
            branches: &[],
            tags: &[],
            head,
            worktree,
            tag_time: &no_time,
        };
        let text = |mode: RefPickerMode, source: RefSource<'_>| {
            mode.placeholder_for(&source).map(|text| text.to_string())
        };
        assert_eq!(
            text(RefPickerMode::Merge, source(Some("topic"), Some("wt"))).as_deref(),
            Some("Merge a branch into topic…")
        );
        assert_eq!(
            text(RefPickerMode::Switch, source(Some("topic"), Some("wt"))).as_deref(),
            Some("Switch worktree wt to a branch or tag…")
        );
        assert_eq!(
            text(RefPickerMode::Switch, source(Some("main"), None)),
            None
        );
        assert_eq!(text(RefPickerMode::Merge, source(None, None)), None);
    }

    fn ids(rows: &[PickerRow]) -> Vec<&str> {
        rows.iter().map(|row| row.id.as_ref()).collect()
    }

    fn sample() -> (Vec<BranchInfo>, Vec<TagInfo>) {
        let branches = vec![
            branch("main", false, Some(100)),
            branch("older", false, Some(50)),
            branch("newer", false, Some(200)),
            branch("origin/main", true, Some(100)),
            branch("origin/HEAD", true, Some(100)),
            branch("origin/feature", true, Some(300)),
        ];
        (branches, vec![tag("v1.0", 1)])
    }

    #[test]
    fn switching_offers_every_kind_newest_first_without_the_current_branch() {
        let (branches, tags) = sample();
        let rows = rows_for(&branches, &tags, Some("main"), RefPickerMode::Switch);
        assert_eq!(
            ids(&rows),
            [
                "local:newer",
                "local:older",
                "remote:origin/feature",
                "remote:origin/main",
                "tag:v1.0"
            ]
        );
    }

    #[test]
    fn merging_leaves_out_tags_and_deleting_offers_only_local_branches() {
        let (branches, tags) = sample();
        let merge = rows_for(&branches, &tags, Some("main"), RefPickerMode::Merge);
        assert!(!ids(&merge).iter().any(|id| id.starts_with("tag:")));
        assert!(ids(&merge).contains(&"remote:origin/main"));

        let delete = rows_for(&branches, &tags, Some("main"), RefPickerMode::Delete);
        assert_eq!(ids(&delete), ["local:newer", "local:older"]);
    }

    #[test]
    fn each_row_carries_its_kind_as_a_facet_for_the_chips() {
        let (branches, tags) = sample();
        let rows = rows_for(&branches, &tags, Some("main"), RefPickerMode::Switch);
        assert_eq!(filter_rows(&rows, "", "local").len(), 2);
        assert_eq!(filter_rows(&rows, "", "remote").len(), 2);
        assert_eq!(filter_rows(&rows, "", "tag").len(), 1);
    }

    #[test]
    fn only_kinds_a_mode_lists_have_a_filter() {
        assert_eq!(chips(RefPickerMode::Switch).len(), 4);
        assert_eq!(chips(RefPickerMode::Merge).len(), 3);
        assert!(chips(RefPickerMode::Delete).is_empty());
    }

    #[test]
    fn a_search_finds_branches_by_any_part_of_their_name() {
        let (branches, tags) = sample();
        let rows = rows_for(&branches, &tags, Some("main"), RefPickerMode::Switch);
        let found: Vec<&str> = filter_rows(&rows, "feat", "")
            .into_iter()
            .map(|index| rows[index].id.as_ref())
            .collect();
        assert_eq!(found, ["remote:origin/feature"]);
        let in_remote: Vec<&str> = filter_rows(&rows, "main", "remote")
            .into_iter()
            .map(|index| rows[index].id.as_ref())
            .collect();
        assert_eq!(in_remote, ["remote:origin/main"]);
    }

    #[test]
    fn a_branch_away_from_its_upstream_says_by_how_much() {
        let mut ahead = branch("feature", false, None);
        ahead.upstream = Some("origin/feature".into());
        ahead.ahead = Some(2);
        ahead.behind = Some(1);
        let mut level = branch("level", false, None);
        level.ahead = Some(0);
        level.behind = Some(0);
        let rows = rows_for(&[ahead, level], &[], None, RefPickerMode::Switch);
        assert_eq!(rows[0].trailing.as_deref(), Some("↑2 ↓1"));
        assert_eq!(rows[0].secondary.as_deref(), Some("tracks origin/feature"));
        assert_eq!(rows[1].trailing, None, "a level branch shows nothing");
    }

    #[test]
    fn deleting_marks_a_branch_that_is_not_merged() {
        let mut unmerged = branch("wip", false, None);
        unmerged.is_merged_into_head = Some(false);
        let mut merged = branch("done", false, None);
        merged.is_merged_into_head = Some(true);
        let rows = rows_for(
            &[unmerged.clone(), merged],
            &[],
            None,
            RefPickerMode::Delete,
        );
        assert_eq!(rows[0].badges.len(), 1);
        assert!(rows[1].badges.is_empty());

        let switching = rows_for(&[unmerged], &[], None, RefPickerMode::Switch);
        assert!(switching[0].badges.is_empty(), "only a delete warns");
    }

    #[test]
    fn a_picked_row_says_which_ref_it_is() {
        assert_eq!(
            parse_ref_id("remote:origin/fix:colon"),
            Some(PickedRef {
                kind: RefKind::Remote,
                name: "origin/fix:colon".into()
            })
        );
        assert_eq!(
            parse_ref_id("tag:v1.0").map(|picked| picked.kind),
            Some(RefKind::Tag)
        );
        assert_eq!(parse_ref_id("local:"), None);
        assert_eq!(parse_ref_id("branch:main"), None);
        assert_eq!(parse_ref_id("main"), None);
    }

    #[test]
    fn switching_to_a_tracked_remote_branch_checks_out_its_local_branch() {
        let mut local = branch("feature", false, None);
        local.upstream = Some("origin/feature".into());
        let branches = vec![local, branch("origin/feature", true, None)];
        let remote = PickedRef {
            kind: RefKind::Remote,
            name: "origin/feature".into(),
        };
        assert_eq!(local_branch_for(&remote, &branches), Some("feature"));

        let untracked = PickedRef {
            kind: RefKind::Remote,
            name: "origin/other".into(),
        };
        assert_eq!(local_branch_for(&untracked, &branches), None);
        let local = PickedRef {
            kind: RefKind::Local,
            name: "feature".into(),
        };
        assert_eq!(local_branch_for(&local, &branches), Some("feature"));
    }
}
